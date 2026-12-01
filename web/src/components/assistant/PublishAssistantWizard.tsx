import { useEffect, useMemo, useState, type ReactNode } from 'react'
import Modal from '../Modal'
import FieldError from '../FieldError'
import { MemoryNoteChecklist } from './MemoryExportDialog'
import { initials } from '../marketplace/shared'
import { MEMORY_CATEGORY_LABEL } from '../../store/memoryItems'
import {
  PublishFailure,
  checkPublish,
  getPublishPlan,
  publishAssistant,
  type PlanSkill,
  type PublishCheck,
  type PublishInput,
  type PublishPlan,
  type PublishProblem,
  type PublishResult,
  type PublishedPart,
  type Share,
} from '../../store/assistantBundles'

type Scope = Exclude<Share, 'out'>
type Step = 'where' | 'parts' | 'memory' | 'check'
const STEP_LABEL: Record<Step, string> = {
  where: 'Where',
  parts: 'Parts',
  memory: 'Memory',
  check: 'Check & publish',
}
const MAX_SUMMARY = 200
// The server's limits (`format::MAX_CHANGES`, `MAX_CHANGE_CHARS`).
const MAX_CHANGES = 12
const MAX_CHANGE_CHARS = 200

/** One choice a part offers. `key` is unique in its list (`team:<id>`). */
interface Opt {
  key: string
  label: string
  scope: Share
  teamId?: string
}

const ONLY_ME: Opt = { key: 'private', label: 'Only me', scope: 'private' }
const LEAVE_OUT: Opt = { key: 'out', label: 'Leave out', scope: 'out' }
const teamOpt = (id: string, name: string): Opt => ({
  key: `team:${id}`,
  label: name,
  scope: 'team',
  teamId: id,
})

/** "Fixed" parts have no choice: a public skill goes as a requirement, a
 *  skill with a problem can only be left out. */
type PartRule = { fixed: Opt; why: string } | { options: Opt[] }

/** Plain words for a part's `where` (`hub`, `team:<id>`, `local`). */
function whereLabel(where: string, plan: PublishPlan): string {
  if (where === 'hub') return 'Everyone'
  if (where === 'local') return 'Only me'
  if (where.startsWith('team:')) {
    const id = where.slice(5)
    return plan.teams.find((t) => t.id === id)?.name ?? 'A team'
  }
  return where
}

function Problems({ problems, testId }: { problems: PublishProblem[]; testId: string }) {
  if (problems.length === 0) return null
  return (
    <ul className="bundle-problems" data-testid={testId}>
      {problems.map((p, i) => (
        <li key={i} className="bundle-problem">
          <b>{p.part}</b>: {p.message}
          {p.findings && p.findings.length > 0 && (
            <ul className="bundle-findings">
              {p.findings.map((f, j) => (
                <li key={j}>
                  Line {f.line}: <code>{f.excerpt}</code>
                </li>
              ))}
            </ul>
          )}
        </li>
      ))}
    </ul>
  )
}

function PublishedList({ parts, plan }: { parts: PublishedPart[]; plan: PublishPlan }) {
  return (
    <ul className="assistant-row-list" data-testid="bundle-publish-published">
      {parts.map((p) => (
        <li key={`${p.kind}:${p.name}`} className="assistant-row">
          <span className="assistant-row-mono" aria-hidden="true">
            {initials(p.name)}
          </span>
          <span className="assistant-row-main">
            <span className="assistant-row-title">
              {p.kind === 'assistant'
                ? plan.assistant.name
                : p.kind === 'memory'
                  ? 'Memory'
                  : `Skill · ${p.name}`}
            </span>
            <span className="assistant-row-sub">
              v{p.version} · to {p.to}
            </span>
          </span>
        </li>
      ))}
    </ul>
  )
}

/**
 * Publish an assistant with the skills and memory it brings: Where → Parts
 * → Memory (when memory goes along) → Check & publish. No part can be
 * shared more widely than the assistant (the server checks that too); parts
 * go out first and the assistant last.
 */
export default function PublishAssistantWizard({
  assistantId,
  assistantName,
  onClose,
  onPublished,
}: {
  assistantId: string
  assistantName: string
  onClose: () => void
  onPublished?: () => void
}) {
  const [plan, setPlan] = useState<PublishPlan | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [step, setStep] = useState<Step>('where')
  const [scope, setScope] = useState<Scope>('private')
  const [teamId, setTeamId] = useState('')
  const [summary, setSummary] = useState('')
  const [skillPick, setSkillPick] = useState<Record<string, string>>({})
  const [memoryPick, setMemoryPick] = useState<string | null>(null)
  const [ticked, setTicked] = useState<boolean[]>([])
  const [check, setCheck] = useState<PublishCheck | null>(null)
  const [checkError, setCheckError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [result, setResult] = useState<PublishResult | null>(null)
  const [failure, setFailure] = useState<PublishFailure | null>(null)
  const [changes, setChanges] = useState('')

  useEffect(() => {
    let cancelled = false
    getPublishPlan(assistantId)
      .then((p) => {
        if (cancelled) return
        setPlan(p)
        setTicked(p.memory.map((n) => n.include))
        const linked = p.teams.find((t) => t.source_id)
        if (linked) setTeamId(linked.id)
        // Published before: start from what was chosen then.
        const last = p.previous
        if (!last) return
        const key = (c: { scope: Share; team_id?: string | null }) =>
          c.scope === 'team' ? `team:${c.team_id}` : c.scope
        setScope(last.scope)
        if (last.team_id) setTeamId(last.team_id)
        setSummary(last.summary)
        setSkillPick(Object.fromEntries(last.skills.map((s) => [s.id, key(s)])))
        setMemoryPick(key(last.memory))
        setChanges(last.changes.join('\n'))
      })
      .catch((e: unknown) => !cancelled && setLoadError(e instanceof Error ? e.message : String(e)))
    return () => {
      cancelled = true
    }
  }, [assistantId])

  const linkedTeams = useMemo(() => (plan?.teams ?? []).filter((t) => t.source_id), [plan])
  const team = linkedTeams.find((t) => t.id === teamId) ?? null
  const scopeLabel =
    scope === 'public' ? 'Everyone' : scope === 'team' ? (team?.name ?? 'a team') : 'only you'

  /** What a skill may be shared as, given the assistant's scope. */
  const skillRule = (s: PlanSkill): PartRule => {
    if (s.problem) return { fixed: LEAVE_OUT, why: s.problem }
    if (s.origin === 'public') {
      return {
        fixed: { key: 'public', label: 'Everyone', scope: 'public' },
        why: `Already public · linked as a requirement (v${s.version})`,
      }
    }
    if (scope === 'private') return { options: [ONLY_ME, LEAVE_OUT] }
    if (scope === 'team') {
      const own = team && (s.origin === 'local' || s.team_id === team.id)
      return {
        options: own ? [teamOpt(team.id, team.name), ONLY_ME, LEAVE_OUT] : [ONLY_ME, LEAVE_OUT],
      }
    }
    // Everyone.
    if (s.origin === 'team') {
      const t = plan?.teams.find((x) => x.id === s.team_id)
      return {
        options: t ? [teamOpt(t.id, t.name), ONLY_ME, LEAVE_OUT] : [ONLY_ME, LEAVE_OUT],
      }
    }
    return {
      options: [
        { key: 'public', label: 'Everyone', scope: 'public' },
        ...linkedTeams.map((t) => teamOpt(t.id, t.name)),
        ONLY_ME,
        LEAVE_OUT,
      ],
    }
  }

  const memoryOptions = (): Opt[] => {
    if (scope === 'private') return [ONLY_ME, LEAVE_OUT]
    if (scope === 'team')
      return team ? [teamOpt(team.id, team.name), ONLY_ME, LEAVE_OUT] : [ONLY_ME, LEAVE_OUT]
    return [
      { key: 'public', label: 'Everyone', scope: 'public' },
      ...linkedTeams.map((t) => teamOpt(t.id, t.name)),
      ONLY_ME,
      LEAVE_OUT,
    ]
  }

  /** The stored pick while it is still offered, else the widest choice. */
  const effective = (options: Opt[], picked: string | undefined | null): Opt =>
    options.find((o) => o.key === picked) ?? options[0]

  const skillChoice = (s: PlanSkill): Opt => {
    const r = skillRule(s)
    return 'fixed' in r ? r.fixed : effective(r.options, skillPick[s.id])
  }
  const hasMemory = (plan?.memory.length ?? 0) > 0
  // Notes are the personal part: they go to everyone only when picked, and
  // an Everyone assistant never guesses between several teams.
  const memoryDefault = (options: Opt[]): Opt =>
    scope === 'public' && linkedTeams.length > 1
      ? ONLY_ME
      : options.find((o) => o.scope !== 'public')!
  const memoryChoice = hasMemory
    ? (memoryOptions().find((o) => o.key === memoryPick) ?? memoryDefault(memoryOptions()))
    : LEAVE_OUT
  const memoryOn = memoryChoice.scope !== 'out'
  const steps: Step[] = memoryOn
    ? ['where', 'parts', 'memory', 'check']
    : ['where', 'parts', 'check']
  const at = Math.max(0, steps.indexOf(step))
  const keptNotes = (plan?.memory ?? []).filter((_, i) => ticked[i])

  // A changelog goes out with a team or public version; a private preset
  // keeps none, so the field is only offered for those.
  const askChanges = !!plan?.previous && scope !== 'private'
  const changeLines = askChanges
    ? changes
        .split('\n')
        .map((l) => l.trim())
        .filter(Boolean)
    : []
  const changesErr =
    changeLines.length > MAX_CHANGES
      ? `Use ${MAX_CHANGES} lines or fewer`
      : changeLines.some((l) => l.length > MAX_CHANGE_CHARS)
        ? `Keep each line to ${MAX_CHANGE_CHARS} characters`
        : ''
  const input = (): PublishInput => ({
    scope,
    team_id: scope === 'team' ? teamId : undefined,
    summary: summary.trim(),
    changes: askChanges ? changeLines : undefined,
    skills: (plan?.skills ?? []).map((s) => {
      const c = skillChoice(s)
      return { id: s.id, scope: c.scope, team_id: c.teamId }
    }),
    memory: memoryOn
      ? {
          scope: memoryChoice.scope,
          team_id: memoryChoice.teamId,
          notes: keptNotes.map((n) => ({ category: n.category, text: n.text })),
        }
      : { scope: 'out', notes: [] },
  })

  const runCheck = () => {
    setCheck(null)
    setCheckError(null)
    setBusy(true)
    checkPublish(assistantId, input())
      .then(setCheck)
      .catch((e: unknown) => setCheckError(e instanceof Error ? e.message : String(e)))
      .finally(() => setBusy(false))
  }

  const go = (next: Step) => {
    setStep(next)
    if (next === 'check') runCheck()
  }

  const publish = () => {
    setBusy(true)
    setFailure(null)
    publishAssistant(assistantId, input())
      .then((r) => {
        setResult(r)
        onPublished?.()
      })
      .catch((e: unknown) =>
        setFailure(e instanceof PublishFailure ? e : new PublishFailure(String(e), [], [])),
      )
      .finally(() => setBusy(false))
  }

  const title = `Publish “${assistantName}”`

  if (loadError || !plan) {
    return (
      <Modal onClose={onClose} maxWidth={720} className="bundle-modal" data-testid="bundle-publish">
        <h2>{title}</h2>
        {loadError ? (
          <p className="form-error" role="alert" data-testid="bundle-publish-load-error">
            {loadError}
          </p>
        ) : (
          <p className="form-hint">Loading…</p>
        )}
        <div className="form-actions">
          <button type="button" className="btn-secondary" onClick={onClose}>
            Close
          </button>
        </div>
      </Modal>
    )
  }

  if (result) {
    const where = whereLabel(result.preset.where, plan)
    const url =
      result.preset.url && /^https?:\/\//.test(result.preset.url) ? result.preset.url : null
    return (
      <Modal onClose={onClose} maxWidth={720} className="bundle-modal" data-testid="bundle-publish">
        <h2>Published</h2>
        <p data-testid="bundle-publish-done">
          {result.preset.where === 'local'
            ? `${plan.assistant.name} is saved as a private preset (v${result.preset.version}).`
            : `${plan.assistant.name} v${result.preset.version} is shared with ${where}.`}
          {url && (
            <>
              {' '}
              <a href={url} target="_blank" rel="noreferrer noopener">
                Open its page
              </a>
            </>
          )}
        </p>
        {result.published.length > 0 && <PublishedList parts={result.published} plan={plan} />}
        {result.left_out.length > 0 && (
          <p className="form-hint">Not shared: {result.left_out.join(', ')}.</p>
        )}
        <div className="form-actions">
          <button
            type="button"
            className="btn-primary"
            onClick={onClose}
            data-testid="bundle-publish-close"
          >
            Done
          </button>
        </div>
      </Modal>
    )
  }

  // ── Steps ──────────────────────────────────────────────────────────
  let body: ReactNode
  let reason = ''
  if (step === 'where') {
    const noLinked = linkedTeams.length === 0
    const unlinked = plan.teams.filter((t) => !t.source_id)
    if (scope === 'team' && !team) reason = 'Choose a team'
    else if (summary.length > MAX_SUMMARY) reason = `Use ${MAX_SUMMARY} characters or fewer`
    else if (changesErr) reason = 'Shorten what changed'
    const options: { id: Scope; label: string; hint: ReactNode; off?: string }[] = [
      { id: 'private', label: 'Only me', hint: 'Stays on this server as a private preset.' },
      {
        id: 'team',
        label: 'A team',
        hint: 'Members of the team can install it.',
        off: noLinked
          ? plan.teams.length === 0
            ? 'This PeckBoard is not in a team yet. Create or join one in Settings → Marketplace → Teams.'
            : `Link a skill source to ${unlinked.map((t) => t.name).join(', ')} in Settings → Marketplace → Installed → Sources first.`
          : undefined,
      },
      {
        id: 'public',
        label: 'Everyone',
        hint: 'Listed on the public hub.',
        off: plan.public_source ? undefined : 'The public hub is not set up on this server.',
      },
    ]
    body = (
      <>
        <p className="form-hint">
          Who can find and install {plan.assistant.name}? Its skills and memory can be shared more
          narrowly in the next step, never more widely.
        </p>
        <div className="bundle-scope" role="radiogroup" aria-label="Who can install it">
          {options.map((o) => (
            <label
              key={o.id}
              className={`bundle-scope-option${scope === o.id ? ' bundle-scope-option--on' : ''}${o.off ? ' bundle-scope-option--off' : ''}`}
              data-testid={`bundle-scope-${o.id}`}
            >
              <input
                type="radio"
                name="bundle-scope"
                checked={scope === o.id}
                disabled={!!o.off}
                onChange={() => setScope(o.id)}
              />
              <span className="bundle-scope-text">
                <b>{o.label}</b>
                <small>{o.off ?? o.hint}</small>
                {o.id === 'team' && !o.off && (
                  <select
                    className="form-input bundle-team-select"
                    aria-label="Team"
                    value={teamId}
                    onChange={(e) => {
                      setTeamId(e.target.value)
                      setScope('team')
                    }}
                    data-testid="bundle-team"
                  >
                    {linkedTeams.map((t) => (
                      <option key={t.id} value={t.id}>
                        {t.name}
                      </option>
                    ))}
                  </select>
                )}
              </span>
            </label>
          ))}
        </div>
        <div className="form-field">
          <label className="form-label" htmlFor="bundle-summary">
            What it does
          </label>
          <input
            id="bundle-summary"
            className="form-input"
            value={summary}
            maxLength={MAX_SUMMARY + 20}
            placeholder={`The assistant ${plan.assistant.name}.`}
            onChange={(e) => setSummary(e.target.value)}
            data-testid="bundle-summary"
          />
          <p className="form-hint">One line people see before they install it.</p>
          <FieldError
            message={summary.length > MAX_SUMMARY ? `Use ${MAX_SUMMARY} characters or fewer` : ''}
          />
        </div>
        {askChanges && plan.previous && (
          <div className="form-field">
            <label className="form-label" htmlFor="bundle-changes">
              What changed since v{plan.previous.version}
            </label>
            <textarea
              id="bundle-changes"
              className="form-input"
              rows={4}
              value={changes}
              onChange={(e) => setChanges(e.target.value)}
              data-testid="bundle-changes"
            />
            <p className="form-hint">One line per change. People see this before they update.</p>
            <FieldError message={changesErr} testId="bundle-changes-error" />
          </div>
        )}
      </>
    )
  } else if (step === 'parts') {
    const row = (
      key: string,
      mono: string,
      title: string,
      sub: string,
      rule: PartRule,
      value: Opt,
      onPick: (k: string) => void,
    ) => (
      <li key={key} className="assistant-row bundle-part" data-testid={`bundle-part-${key}`}>
        <span className="assistant-row-mono" aria-hidden="true">
          {mono}
        </span>
        <span className="assistant-row-main">
          <span className="assistant-row-title">{title}</span>
          <span className="assistant-row-sub">{sub}</span>
          {'fixed' in rule && rule.fixed.scope === 'out' && (
            <span className="bundle-part-problem" data-testid={`bundle-part-problem-${key}`}>
              {rule.why}
            </span>
          )}
        </span>
        {'fixed' in rule ? (
          <span
            className={`list-view-tag${rule.fixed.scope === 'public' ? ' assistant-scope-tag--public' : ''}`}
            data-testid={`bundle-part-fixed-${key}`}
          >
            {rule.fixed.scope === 'public' ? rule.why : 'Leave out'}
          </span>
        ) : (
          <span className="bundle-choice" role="radiogroup" aria-label={`Who gets ${title}`}>
            {rule.options.map((o) => (
              <button
                key={o.key}
                type="button"
                role="radio"
                aria-checked={value.key === o.key}
                className={value.key === o.key ? 'bundle-choice-on' : ''}
                onClick={() => onPick(o.key)}
                data-testid={`bundle-choice-${key}-${o.key}`}
              >
                {o.label}
              </button>
            ))}
          </span>
        )}
      </li>
    )
    body = (
      <>
        <p className="form-hint">
          {plan.assistant.name} is shared with <b>{scopeLabel}</b>. Choose who gets each part.
        </p>
        {plan.skills.length === 0 && !hasMemory ? (
          <p className="assistant-tab-empty">
            {plan.assistant.name} has no skills or memory yet, so only its job is published.
          </p>
        ) : (
          <ul className="assistant-row-list">
            {plan.skills.map((s) => {
              const rule = skillRule(s)
              const origin =
                s.origin === 'local'
                  ? 'Private skill · only on this server'
                  : s.origin === 'team'
                    ? `Team skill · ${s.source_name ?? 'team source'}`
                    : `Public skill · ${s.source_name ?? 'public hub'}`
              return row(
                s.name,
                initials(s.name),
                `Skill · ${s.name}`,
                `${origin} · v${s.version}`,
                rule,
                skillChoice(s),
                (k) => setSkillPick((m) => ({ ...m, [s.id]: k })),
              )
            })}
            {hasMemory &&
              row(
                'memory',
                String(plan.memory.length),
                'Memory',
                `What ${plan.assistant.name} remembers · ${plan.memory.length} ${plan.memory.length === 1 ? 'note' : 'notes'}`,
                { options: memoryOptions() },
                memoryChoice,
                setMemoryPick,
              )}
          </ul>
        )}
        <p className="form-hint">
          {scope !== 'private' &&
            '“Only me” parts stay on this server and are not part of what is published; people install the assistant without them. '}
          The names and versions of the parts are visible to anyone who can see the assistant.
        </p>
      </>
    )
  } else if (step === 'memory') {
    if (keptNotes.length === 0) reason = 'Tick at least one note, or leave memory out'
    const flagged = plan.memory.filter((n) => n.flags.length > 0).length
    body = (
      <>
        <p className="form-hint">
          Memory goes to <b>{memoryChoice.label}</b>. Every note that goes out is listed. Untick any
          you&rsquo;d rather keep.
          {memoryChoice.scope === 'public' && ' Anyone will be able to read these notes.'}
          {flagged > 0 &&
            ` The check found ${flagged} that ${flagged === 1 ? 'looks' : 'look'} personal or secret and unticked ${flagged === 1 ? 'it' : 'them'}.`}
        </p>
        <MemoryNoteChecklist
          notes={plan.memory}
          ticked={ticked}
          onChange={setTicked}
          tickMeans="share it"
          testIdPrefix="bundle-memory"
        />
      </>
    )
  } else {
    const groups = new Map<string, string[]>()
    const add = (where: string, what: string) =>
      groups.set(where, [...(groups.get(where) ?? []), what])
    if (check) {
      add(check.preset.where, plan.assistant.name)
      for (const p of check.parts) {
        add(
          p.where,
          p.kind === 'memory'
            ? `Memory (${p.notes ?? 0} ${p.notes === 1 ? 'note' : 'notes'})`
            : `${p.name} v${p.version ?? ''}`,
        )
      }
    }
    const published = check
      ? plan.skills.filter((s) =>
          check.parts.some((p) => p.kind === 'skill' && p.name === s.name && s.origin !== 'public'),
        )
      : []
    if (busy && !check) reason = 'Checking…'
    else if (checkError) reason = 'Fix the problem above first'
    else if (check && !check.ok)
      reason = 'Fix the problems above first, or go back and leave those parts out'
    body = (
      <>
        {checkError && (
          <p className="form-error" role="alert" data-testid="bundle-check-error">
            {checkError}
          </p>
        )}
        {!check && !checkError && <p className="form-hint">Checking…</p>}
        {check && (
          <>
            <p className="form-hint">Who gets what:</p>
            <div className="bundle-summary" data-testid="bundle-check-summary">
              {[...groups.entries()].map(([where, what]) => (
                <div key={where} className="bundle-summary-cell">
                  <small>{whereLabel(where, plan)}</small>
                  <b>{what.join(', ')}</b>
                </div>
              ))}
              {check.left_out.length > 0 && (
                <div className="bundle-summary-cell" data-testid="bundle-check-left-out">
                  <small>Not shared</small>
                  <b>{check.left_out.join(', ')}</b>
                </div>
              )}
            </div>
            <Problems problems={check.problems} testId="bundle-check-problems" />
            {check.ok && (
              <p className="form-hint" data-testid="bundle-check-ok">
                Everything passes the content check. Order: skills, then memory, then the assistant.
              </p>
            )}
            <details className="bundle-read" data-testid="bundle-check-read">
              <summary>Read every item as it will appear</summary>
              <span className="form-label">Job</span>
              <pre className="assistant-preset-job">{plan.assistant.job}</pre>
              {published.map((s) => (
                <div key={s.id}>
                  <span className="form-label">
                    Skill · {s.name} v{s.version}
                  </span>
                  <pre className="assistant-preset-job">{s.body}</pre>
                </div>
              ))}
              {memoryOn && keptNotes.length > 0 && (
                <>
                  <span className="form-label">Memory</span>
                  <ul className="bundle-notes">
                    {keptNotes.map((n, i) => (
                      <li key={i}>
                        <span className="memory-export-category">
                          {MEMORY_CATEGORY_LABEL[n.category] ?? n.category}
                        </span>
                        <span>{n.text}</span>
                      </li>
                    ))}
                  </ul>
                </>
              )}
            </details>
          </>
        )}
        {failure && (
          <div className="bundle-failure" role="alert" data-testid="bundle-publish-error">
            <p className="form-error">Not published: {failure.message}</p>
            {failure.published.length > 0 && (
              <>
                <p className="form-hint">These parts had already gone out and stay there:</p>
                <PublishedList parts={failure.published} plan={plan} />
              </>
            )}
            <Problems problems={failure.problems} testId="bundle-publish-problems" />
          </div>
        )}
      </>
    )
  }

  const last = at === steps.length - 1
  return (
    <Modal
      onClose={busy ? undefined : onClose}
      maxWidth={720}
      className="bundle-modal"
      data-testid="bundle-publish"
    >
      <h2>{title}</h2>
      <ol className="bundle-steps" aria-label="Steps">
        {steps.map((s, i) => (
          <li
            key={s}
            className={i === at ? 'bundle-step--on' : i < at ? 'bundle-step--done' : ''}
            aria-current={i === at ? 'step' : undefined}
          >
            <i aria-hidden="true">{i < at ? '✓' : i + 1}</i>
            <span>{STEP_LABEL[s]}</span>
          </li>
        ))}
      </ol>
      <div className="bundle-body" data-testid={`bundle-step-${step}`}>
        {body}
      </div>
      <div className="form-actions">
        {reason && (
          <span className="form-actions-reason" data-testid="bundle-publish-reason">
            {reason}
          </span>
        )}
        {at > 0 ? (
          <button
            type="button"
            className="btn-secondary"
            onClick={() => {
              setFailure(null)
              setStep(steps[at - 1])
            }}
            disabled={busy}
            data-testid="bundle-publish-back"
          >
            Back
          </button>
        ) : (
          <button type="button" className="btn-secondary" onClick={onClose} disabled={busy}>
            Cancel
          </button>
        )}
        {last ? (
          <button
            type="button"
            className="btn-primary"
            onClick={publish}
            disabled={busy || !!reason || !check?.ok}
            data-testid="bundle-publish-submit"
          >
            {busy && check ? 'Publishing…' : 'Publish'}
          </button>
        ) : (
          <button
            type="button"
            className="btn-primary"
            onClick={() => go(steps[at + 1])}
            disabled={busy || !!reason}
            data-testid="bundle-publish-next"
          >
            Next
          </button>
        )}
      </div>
    </Modal>
  )
}

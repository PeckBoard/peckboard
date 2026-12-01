import { useState } from 'react'
import Modal from '../Modal'
import FieldError from '../FieldError'
import {
  findingLabel,
  GuardError,
  publishSkill,
  useSkillsStore,
  type GuardFinding,
  type PublishResult,
  type Skill,
  type SkillSource,
} from '../../store/skills'

/** What is being shared: a skill (the default), an assistant preset or a
 *  memory item. All go through the same publish pipeline and content check;
 *  only the words and test ids differ. */
type Noun = 'skill' | 'preset' | 'memory'

interface Props {
  skill: Pick<Skill, 'id' | 'name'> & { version?: string | null }
  noun?: Noun
  /** Defaults to `publishSkill`. */
  publish?: (id: string, targetSourceId: string) => Promise<PublishResult>
  /** Defaults to `skill-publish` (the skills e2e depends on those ids). */
  testIdPrefix?: string
  onClose: () => void
}

const COPY: Record<
  Noun,
  {
    heading: string
    hint: string
    label: string
    publicOption: string
    noTarget: string
    refused: string
    failed: string
    action: string
    busy: string
    done: (target: string) => string
    unchanged: (target: string) => string
    publicDone: string
    publicHint: string
  }
> = {
  skill: {
    heading: 'Publish',
    hint: 'Publishes the newest version. Teammates subscribed to a team repository get it on their next sync; Peckboard Public puts it in the public catalog for everyone. The text is checked for secrets and internal details first.',
    label: 'Publish to',
    publicOption: 'public catalog',
    noTarget: 'No repository to publish to. Add a team repository on the Sources tab.',
    refused:
      'Not published: this looks like proprietary content. Edit the skill to remove these and try again.',
    failed: 'Failed to publish',
    action: 'Publish',
    busy: 'Publishing…',
    done: (t) => `Published to ${t}.`,
    unchanged: (t) => `${t} already has this version — nothing new to push.`,
    publicDone: 'Published to Peckboard Public.',
    publicHint:
      "It shows up in the public catalog within a minute. Published versions can't change: to update it, edit the skill and publish the new version.",
  },
  preset: {
    heading: 'Share',
    hint: 'Shares the newest version. People using the same team repository can add it from their preset browser; Peckboard Public lists it for everyone. The text is checked for secrets and internal details first.',
    label: 'Share with',
    publicOption: 'everyone',
    noTarget:
      'No team repository to share with. Add one under Settings → Marketplace → Installed → Sources, then come back.',
    refused:
      'Not shared: this looks like private or internal content. Edit the preset to remove these and try again.',
    failed: 'Failed to share',
    action: 'Share',
    busy: 'Sharing…',
    done: (t) => `Shared with ${t}.`,
    unchanged: (t) => `${t} already has this version — nothing new to share.`,
    publicDone: 'Shared on Peckboard Public.',
    publicHint:
      "Everyone can find it in the public catalog within a minute. A shared version can't change: to update it, edit the preset and share it again.",
  },
  memory: {
    heading: 'Share',
    hint: 'Shares the newest version. People using the same team repository can add these notes to their assistants. The notes are checked for secrets and personal details first.',
    label: 'Share with',
    publicOption: 'everyone',
    noTarget:
      'No team repository to share with. Add one under Settings → Marketplace → Installed → Sources, then come back.',
    refused:
      'Not shared: some notes look like private or internal details. Remove them and try again.',
    failed: 'Failed to share',
    action: 'Share',
    busy: 'Sharing…',
    done: (t) => `Shared with ${t}.`,
    unchanged: (t) => `${t} already has this version — nothing new to share.`,
    publicDone: 'Shared on Peckboard Public.',
    publicHint: 'Everyone can find it in the public catalog within a minute.',
  },
}

/**
 * Share a local skill's (or private preset's) newest version. A team
 * repository gets it committed and pushed; Peckboard Public (the hosted
 * catalog) publishes it right away, signed by this install. The
 * proprietary-content check runs first either way (and again on the public
 * side); its findings are listed here.
 */
export default function SkillPublishModal({
  skill,
  noun = 'skill',
  publish = publishSkill,
  testIdPrefix = 'skill-publish',
  onClose,
}: Props) {
  const copy = COPY[noun]
  const tid = (s: string) => `${testIdPrefix}-${s}`
  const sources = useSkillsStore((s) => s.sources)
  const fetchSources = useSkillsStore((s) => s.fetchSources)
  // Team repositories first, then the public catalog.
  const targets: SkillSource[] = [
    ...sources.filter((s) => s.kind === 'team'),
    ...sources.filter((s) => s.kind === 'public'),
  ]
  const [chosen, setChosen] = useState('')
  const targetId = chosen || targets[0]?.id || ''
  const target = targets.find((s) => s.id === targetId)
  const [busy, setBusy] = useState(false)
  const [findings, setFindings] = useState<GuardFinding[]>([])
  const [error, setError] = useState<string | null>(null)
  const [result, setResult] = useState<{ source: SkillSource; res: PublishResult } | null>(null)

  const submit = () => {
    if (!target) return
    setBusy(true)
    setError(null)
    setFindings([])
    publish(skill.id, target.id)
      .then((res) => {
        setResult({ source: target, res })
        if (target.kind === 'team') void fetchSources()
      })
      .catch((err: unknown) => {
        if (err instanceof GuardError) setFindings(err.findings)
        else setError(err instanceof Error ? err.message : copy.failed)
      })
      .finally(() => setBusy(false))
  }

  return (
    <Modal onClose={busy ? () => {} : onClose} maxWidth={640} data-testid={tid('modal')}>
      <h2>
        {copy.heading} {skill.name}{' '}
        {skill.version && <span className="wasm-plugin-version">v{skill.version}</span>}
      </h2>
      {result ? (
        <PublishDone
          source={result.source}
          res={result.res}
          noun={noun}
          testIdPrefix={testIdPrefix}
        />
      ) : (
        <>
          <p className="form-hint">{copy.hint}</p>
          <div className="form-field">
            <label className="form-label" htmlFor={tid('target')}>
              {copy.label}
            </label>
            <select
              id={tid('target')}
              className="form-input"
              value={targetId}
              disabled={busy}
              onChange={(e) => {
                setChosen(e.target.value)
                setFindings([])
                setError(null)
              }}
              data-testid={tid('target')}
            >
              {targets.map((s) => (
                <option key={s.id} value={s.id}>
                  {s.kind === 'public' ? `${s.name} (${copy.publicOption})` : `${s.name} (team)`}
                </option>
              ))}
            </select>
            {targets.length === 0 && <FieldError message={copy.noTarget} />}
            {noun === 'preset' && target?.kind === 'public' && (
              <p className="form-hint" data-testid={tid('public-note')}>
                Everyone using Peckboard will be able to see this preset and its job.
              </p>
            )}
            {findings.length > 0 && (
              <div className="skill-guard-findings" data-testid={tid('findings')}>
                <FieldError message={copy.refused} />
                {findings.map((f, i) => (
                  <FieldError key={i} message={findingLabel(f)} testId={tid('finding')} />
                ))}
              </div>
            )}
          </div>
          {error && (
            <p className="form-error" role="alert" data-testid={tid('error')}>
              {error}
            </p>
          )}
        </>
      )}
      <div className="form-actions">
        {result ? (
          <button
            type="button"
            className="btn-primary"
            onClick={onClose}
            data-testid={tid('close')}
          >
            Close
          </button>
        ) : (
          <>
            <button type="button" className="btn-secondary" onClick={onClose} disabled={busy}>
              Cancel
            </button>
            <button
              type="button"
              className="btn-primary"
              onClick={submit}
              disabled={busy || !target}
              data-testid={tid('submit')}
            >
              {busy ? copy.busy : copy.action}
            </button>
          </>
        )}
      </div>
    </Modal>
  )
}

function PublishDone({
  source,
  res,
  noun,
  testIdPrefix,
}: {
  source: SkillSource
  res: PublishResult
  noun: Noun
  testIdPrefix: string
}) {
  const copy = COPY[noun]
  if (source.kind === 'team') {
    return (
      <div className="skill-publish-result" data-testid={`${testIdPrefix}-result`} role="status">
        <p>{res.committed === false ? copy.unchanged(source.name) : copy.done(source.name)}</p>
        <p className="form-hint">
          In the repository at <code>{res.path}</code>.
        </p>
      </div>
    )
  }
  return (
    <div className="skill-publish-result" data-testid={`${testIdPrefix}-result`} role="status">
      <p>{copy.publicDone}</p>
      {res.url && (
        <p>
          <a href={res.url} target="_blank" rel="noreferrer" data-testid={`${testIdPrefix}-link`}>
            View {res.name ?? `the ${noun}`} v{res.version}
          </a>
        </p>
      )}
      <p className="form-hint">{copy.publicHint}</p>
    </div>
  )
}

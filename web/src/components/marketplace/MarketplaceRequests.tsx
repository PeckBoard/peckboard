import { useEffect, useMemo, useState, type ReactNode } from 'react'
import EmptyState from '../EmptyState'
import FieldError from '../FieldError'
import HelpTip from '../HelpTip'
import RequestReader from './RequestReader'
import { checkCode, codeChars, formatCode, isCompleteCode } from '../../store/hubWeb'
import {
  ACTION_WORDS,
  isDanger,
  requestKey,
  requestTime,
  useMarketplaceStore,
  waitingItems,
  type ActionItem,
  type InstallItem,
  type JoinItem,
  type RequestItem,
  type RequestType,
  type SignInItem,
} from '../../store/marketplace'
import { useVoiceStore, type AssistantInfo } from '../../store/voice'
import { MkIcon } from './bits'
import { ago, initials } from './shared'
import AssistantUpdateDialog from '../assistant/AssistantUpdateDialog'
import '../../styles/marketplace.css'

type View = 'waiting' | 'history'
type KindFilter = 'all' | 'install' | 'join' | 'sign_in' | 'action'

const KIND_FILTERS: { id: KindFilter; label: string }[] = [
  { id: 'all', label: 'All kinds' },
  { id: 'install', label: 'Installs & updates' },
  { id: 'join', label: 'Join requests' },
  { id: 'sign_in', label: 'Sign-ins' },
  { id: 'action', label: 'Website actions' },
]

/** The action kinds a website asks to update or install count as installs. */
function filterType(r: { type: RequestType; kind?: string }): KindFilter {
  if (r.type === 'action' && (r.kind === 'install' || r.kind === 'update')) return 'install'
  return r.type
}

/** Accept-button words for a held website action. */
const CONFIRM_WORDS: Record<string, string> = {
  install: 'Install',
  update: 'Update',
  set_enabled: 'Apply',
  edit_assistant_job: 'Save the job',
  delete_assistant: 'Delete',
  remove_skill: 'Remove',
  remove_member: 'Remove',
  leave_team: 'Leave',
  publish: 'Publish',
  unpublish: 'Unpublish',
  transfer: 'Hand over',
}

function idOf(r: RequestItem): string {
  switch (r.type) {
    case 'install':
    case 'action':
      return r.id
    case 'join':
      return r.request_id
    case 'sign_in':
      return `${r.site}-${r.expires_at}`.replace(/[^A-Za-z0-9.-]/g, '')
  }
}

const KIND_WORD: Record<string, string> = {
  skill: 'skill',
  assistant: 'assistant preset',
  memory: 'memory item',
}

const PART_STATE: Record<string, string> = {
  new: 'new · you can rename it',
  install: 'will be installed',
  installed: 'already installed',
  via_team: 'you already have it through a team',
  differs: 'you have another version',
  excluded: 'not included',
}

interface Rendered {
  icon: 'install' | 'team' | 'sign' | 'danger' | 'action'
  kind: string
  head: ReactNode
  sub: ReactNode
  detail: ReactNode
  accept: string
  /** Why Accept is off, shown next to it. */
  blocked?: string | null
}

type Choices = Record<string, 'keep' | 'take'>

function InstallParts({
  r,
  choices,
  onChoose,
}: {
  r: InstallItem
  choices: Choices
  onChoose: (name: string, choice: 'keep' | 'take') => void
}) {
  if (!r.parts || r.parts.length === 0) return null
  return (
    <div className="mk-bundle" data-testid={`request-bundle-${r.id}`}>
      {r.parts.map((p) => (
        <div
          key={`${p.kind}:${p.name}`}
          className={p.state === 'excluded' || p.state === 'via_team' ? 'mk-bundle-dim' : ''}
          data-testid={`request-part-${r.id}-${p.name}`}
        >
          <span className="mk-tile mk-tile--sm">{initials(p.title || p.name)}</span>
          <span>
            {p.kind === 'assistant' ? 'Assistant' : p.kind === 'memory' ? 'Memory' : 'Skill'}{' '}
            <b>{p.title || p.name}</b>
            {p.version ? ` v${p.version}` : ''}
          </span>
          <small>
            {p.state === 'installed' ? (
              <span className="mk-tag mk-tag--ok">already installed</span>
            ) : (
              (p.note ?? PART_STATE[p.state ?? ''] ?? '')
            )}
          </small>
          {p.state === 'differs' && (
            <select
              className="form-input mk-bundle-choice"
              aria-label={`Which version of ${p.name} to use`}
              value={choices[p.name] ?? 'keep'}
              onChange={(e) => onChoose(p.name, e.target.value as 'keep' | 'take')}
              data-testid={`request-choice-${r.id}-${p.name}`}
            >
              <option value="keep">Keep mine</option>
              <option value="take">Take v{p.version}</option>
            </select>
          )}
        </div>
      ))}
    </div>
  )
}
/** The assistants a memory item's notes can go to: those with a
 *  conversation (notes live on it). Loads the roster on first use. */
function useTargets(active: boolean): AssistantInfo[] {
  const assistants = useVoiceStore((s) => s.assistants)
  const loadAssistants = useVoiceStore((s) => s.loadAssistants)
  useEffect(() => {
    if (active && assistants.length === 0) void loadAssistants()
  }, [active, assistants.length, loadAssistants])
  return useMemo(() => assistants.filter((a) => a.session_id), [assistants])
}

/** The assistant id a memory request installs into: the pick, else the
 *  default assistant; `''` = only into the gallery. */
function useMemoryTarget(active: boolean, picked: string | null): string {
  const targets = useTargets(active)
  if (picked !== null) return picked
  return (targets.find((a) => a.is_default) ?? targets[0])?.id ?? ''
}

function MemoryTarget({
  id,
  value,
  onChange,
}: {
  id: string
  value: string | null
  onChange: (v: string) => void
}) {
  const targets = useTargets(true)
  const current = useMemoryTarget(true, value)
  return (
    <label className="mk-detail-line mk-memory-target">
      Add its notes to{' '}
      <select
        className="form-input mk-bundle-choice"
        value={current}
        onChange={(e) => onChange(e.target.value)}
        data-testid={`request-memory-target-${id}`}
      >
        {targets.map((a) => (
          <option key={a.id} value={a.id}>
            {a.name}
          </option>
        ))}
        <option value="">No assistant for now (keep it in Memory items)</option>
      </select>
    </label>
  )
}

/** A sign-in row's code check: the code the user's own browser shows. */
function SignInCheck({
  r,
  code,
  setCode,
  fingerprint,
  setFingerprint,
}: {
  r: SignInItem
  code: string
  setCode: (c: string) => void
  fingerprint: string | null | undefined
  setFingerprint: (f: string | null | undefined) => void
}) {
  const [checking, setChecking] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const id = idOf(r)
  const check = () => {
    if (!isCompleteCode(code)) return
    setChecking(true)
    setError(null)
    checkCode(code)
      .then((who) => {
        if (who.site && r.site && who.site.toLowerCase() !== r.site.toLowerCase()) {
          setError(`That code is for ${who.site}, not ${r.site}.`)
          setFingerprint(undefined)
          return
        }
        setFingerprint(who.browser_key_fingerprint ?? null)
      })
      .catch((e: unknown) => {
        setError(e instanceof Error ? e.message : String(e))
        setFingerprint(undefined)
      })
      .finally(() => setChecking(false))
  }
  const chars = codeChars(code).length
  return (
    <>
      <form
        className="mk-code-row"
        onSubmit={(e) => {
          e.preventDefault()
          check()
        }}
      >
        <label className="mk-code-label" htmlFor={`request-code-${id}`}>
          Code on that screen
        </label>
        <input
          id={`request-code-${id}`}
          className="form-input mk-code-input"
          value={code}
          placeholder="XXXX-XXXX"
          autoComplete="off"
          autoCapitalize="characters"
          spellCheck={false}
          maxLength={12}
          onChange={(e) => {
            setCode(formatCode(e.target.value))
            setFingerprint(undefined)
            setError(null)
          }}
          data-testid={`request-code-${id}`}
        />
        <button
          type="submit"
          className="btn-secondary btn-sm"
          disabled={chars < 8 || checking}
          data-testid={`request-check-${id}`}
        >
          {checking ? 'Checking…' : 'Check'}
        </button>
      </form>
      {fingerprint !== undefined && (
        <p className="mk-detail-line" data-testid={`request-key-${id}`}>
          {fingerprint ? (
            <>
              Browser key <span className="mk-code">{fingerprint}</span>. Only approve if the code
              and the key match what that screen shows.
            </>
          ) : (
            <>This browser has no key, so it can sign in but not make changes.</>
          )}
        </p>
      )}
      <FieldError message={error ?? undefined} testId={`request-code-error-${id}`} />
    </>
  )
}

function describe(
  r: RequestItem,
  signIn: { fingerprint: string | null | undefined; node: ReactNode },
): Rendered {
  switch (r.type) {
    case 'install': {
      const bundle = (r.parts?.length ?? 0) > 1
      return {
        icon: 'install',
        kind: bundle ? 'Install · assistant with skills and memory' : 'Install',
        head: (
          <>
            {r.kind === 'assistant'
              ? 'Add the assistant preset'
              : `Install the ${KIND_WORD[r.kind] ?? r.kind}`}{' '}
            <b>{r.title || r.name}</b>
            {r.version ? ` v${r.version}` : ''}
            {r.author ? ` by @${r.author}` : ''}
          </>
        ),
        sub: (
          <>
            Asked from {r.site || 'a PeckBoard website'} · {r.browser || 'a signed-in browser'}
          </>
        ),
        detail: null,
        accept: bundle ? 'Install all' : 'Install',
      }
    }
    case 'join': {
      const j = r as JoinItem
      return {
        icon: 'team',
        kind: 'Join request',
        head: (
          <>
            <b>{j.label || 'A server'}</b> wants to join <b>{j.team_name}</b>
          </>
        ),
        sub:
          j.source === 'public'
            ? 'Asked on the team’s public page, without an invite'
            : 'With an invite link',
        detail:
          j.source === 'public' ? (
            <>
              <p className="mk-detail-line mk-warn-text">
                You did not invite this PeckBoard. Approve only if you know who it is.
              </p>
              {j.code && (
                <p className="mk-detail-line">
                  Their PeckBoard shows a request code; ask them to read it to you:{' '}
                  <span className="mk-code" data-testid={`request-join-code-${j.request_id}`}>
                    {j.code}
                  </span>
                </p>
              )}
            </>
          ) : j.can_approve === false ? (
            'This request used an invite made on another server. Approve it on the server that sent the invite.'
          ) : j.genuine === false ? (
            <span className="mk-warn-text">
              This request did not come from someone holding your invite link. Do not approve it.
              Decline it and send your coworker a new invite.
            </span>
          ) : (
            <>
              {j.code ? (
                <>
                  Compare this code with the one on their screen:{' '}
                  <span className="mk-code" data-testid={`request-join-code-${j.request_id}`}>
                    {j.code}
                  </span>
                  .{' '}
                </>
              ) : null}
              Members can read the team’s skills and memory.
            </>
          ),
        accept: 'Approve',
        blocked:
          j.source === 'public'
            ? null
            : j.can_approve === false
              ? 'Approve it on the server that sent the invite.'
              : j.genuine === false
                ? 'Not from your invite link.'
                : null,
      }
    }
    case 'sign_in':
      return {
        icon: 'sign',
        kind: 'Sign-in',
        head: (
          <>
            Sign in to <b>{r.site || 'a PeckBoard website'}</b> as this PeckBoard
          </>
        ),
        sub: (
          <>
            {r.browser || 'A browser'} · the code stops working{' '}
            {new Date(r.expires_at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}
          </>
        ),
        detail: signIn.node,
        accept: 'Approve',
        blocked:
          signIn.fingerprint === undefined ? 'Type the code that screen shows and check it.' : null,
      }
    case 'action': {
      const a = r as ActionItem
      return {
        icon: isDanger(a) ? 'danger' : 'action',
        kind: 'Website action',
        head: <>{a.summary || ACTION_WORDS[a.kind] || 'A website action'}</>,
        sub: (
          <>
            Asked from {a.site || 'a PeckBoard website'} by your signed-in browser
            {a.browser ? ` (${a.browser})` : ''}
          </>
        ),
        detail: (
          <>
            {a.details && (
              <div className="mk-req-fulltext" data-testid={`request-details-${a.id}`}>
                <p className="mk-detail-line mk-req-fulltext-label">{a.details.label}</p>
                <div className="mk-req-fulltext-body" tabIndex={0}>
                  {a.details.text}
                </div>
              </div>
            )}
            <p className="mk-detail-line">
              {isDanger(a)
                ? 'This removes or hands over something. It happens as soon as you accept.'
                : 'Nothing happens until you accept it here.'}
            </p>
          </>
        ),
        accept: CONFIRM_WORDS[a.kind] ?? 'Confirm',
      }
    }
  }
}

function RequestRow({ r }: { r: RequestItem }) {
  const decide = useMarketplaceStore((s) => s.decide)
  const notify = useMarketplaceStore((s) => s.notify)
  const leaving = useMarketplaceStore((s) => s.leaving.includes(requestKey(r)))
  const fresh = useMarketplaceStore((s) => s.fresh.includes(requestKey(r)))
  const [busy, setBusy] = useState<'accept' | 'decline' | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [reading, setReading] = useState(false)
  const [code, setCode] = useState('')
  const [fingerprint, setFingerprint] = useState<string | null | undefined>(undefined)
  const [choices, setChoices] = useState<Choices>({})
  // A memory item's assistant: `null` = not picked yet (the default one).
  const [assistantId, setAssistantId] = useState<string | null>(null)
  const memoryTarget = useMemoryTarget(r.type === 'install' && r.kind === 'memory', assistantId)
  // A held assistant update is reviewed in the update dialog before it runs.
  const targets = r.type === 'action' ? (r.assistants ?? []) : []
  const [targetId, setTargetId] = useState('')
  const target = targets.find((t) => t.id === targetId) ?? targets[0]
  const [reviewing, setReviewing] = useState(false)
  const id = idOf(r)

  const signInNode =
    r.type === 'sign_in' ? (
      <SignInCheck
        r={r}
        code={code}
        setCode={setCode}
        fingerprint={fingerprint}
        setFingerprint={setFingerprint}
      />
    ) : null
  const d = describe(r, { fingerprint, node: signInNode })
  const danger = isDanger(r)

  const run = async (accept: boolean) => {
    setBusy(accept ? 'accept' : 'decline')
    setError(null)
    try {
      // Every skill that differs gets an answer: what the select shows.
      const answers: Choices | undefined =
        r.type === 'install' && r.parts?.some((p) => p.state === 'differs')
          ? Object.fromEntries(
              r.parts
                .filter((p) => p.state === 'differs')
                .map((p) => [p.name, choices[p.name] ?? 'keep']),
            )
          : undefined
      const out = await decide(r, accept, {
        code,
        fingerprint,
        choices: answers,
        assistantId:
          r.type === 'install' && r.kind === 'memory' ? memoryTarget || undefined : undefined,
      })
      setReading(false)
      if (out.failed) {
        notify({ title: `Not done: ${out.message}`, tone: 'warn' })
      } else if (!accept) {
        notify({
          title:
            r.type === 'sign_in'
              ? 'Hidden. The code stops working on its own.'
              : 'Declined. The website already shows it.',
        })
      } else {
        notify({
          title:
            r.type === 'install'
              ? 'Installed. The website already shows it.'
              : r.type === 'sign_in'
                ? 'Signed in. Go back to the website.'
                : 'Done. The website already shows it.',
          detail: out.message ?? undefined,
        })
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(null)
    }
  }

  const time = requestTime(r)
  return (
    <div
      className={`mk-req${fresh ? ' mk-req--new' : ''}${leaving ? ' mk-req--leave' : ''}`}
      data-testid={`request-${r.type}-${id}`}
      data-request-type={r.type}
    >
      <div className={`mk-ico mk-ico--${d.icon}`}>
        <MkIcon name={d.icon} />
      </div>
      <div className="mk-req-text">
        <div className="mk-kind">{d.kind}</div>
        <div className="mk-req-head">{d.head}</div>
        <div className="mk-req-sub">
          {d.sub}
          {time > 0 && <span className="mk-when"> · {ago(time)}</span>}
        </div>
        {(d.detail || r.type === 'install') && (
          <div className="mk-req-detail">
            {r.type === 'install' && (
              <>
                <InstallParts
                  r={r}
                  choices={choices}
                  onChoose={(name, c) => setChoices((m) => ({ ...m, [name]: c }))}
                />
                <p className="mk-detail-line">
                  From this server’s public source. Agents can use it once it is installed.{' '}
                  <button
                    type="button"
                    className="form-link-btn"
                    onClick={() => setReading(true)}
                    data-testid={`request-read-${id}`}
                  >
                    Read it first
                  </button>
                </p>
                {r.kind === 'memory' && (
                  <MemoryTarget id={id} value={assistantId} onChange={setAssistantId} />
                )}
              </>
            )}
            {targets.length > 1 && (
              <label className="mk-detail-line">
                Assistant to update{' '}
                <select
                  className="form-input mk-bundle-choice"
                  value={target?.id}
                  onChange={(e) => setTargetId(e.target.value)}
                  data-testid={`request-update-target-${id}`}
                >
                  {targets.map((t) => (
                    <option key={t.id} value={t.id}>
                      {t.name}
                    </option>
                  ))}
                </select>
              </label>
            )}
            {d.detail}
          </div>
        )}
        <FieldError
          message={reading ? undefined : (error ?? undefined)}
          testId={`request-error-${id}`}
        />
      </div>
      <div className="mk-req-actions">
        {d.blocked && <span className="form-actions-reason mk-reason">{d.blocked}</span>}
        <button
          type="button"
          className="btn-secondary btn-sm"
          onClick={() => void run(false)}
          disabled={busy !== null || leaving}
          data-testid={`request-decline-${id}`}
        >
          {busy === 'decline' ? 'Declining…' : r.type === 'sign_in' ? 'Ignore' : 'Decline'}
        </button>
        <button
          type="button"
          className={`btn-sm ${danger ? 'btn-danger' : 'btn-primary'}`}
          onClick={() => (target ? setReviewing(true) : void run(true))}
          disabled={busy !== null || leaving || !!d.blocked}
          data-testid={`request-accept-${id}`}
        >
          {busy === 'accept' ? 'Working…' : target ? 'Review update…' : d.accept}
        </button>
      </div>
      {reading && r.type === 'install' && (
        <RequestReader
          request={r}
          busy={busy === 'accept' ? 'install' : busy === 'decline' ? 'decline' : null}
          error={error}
          onInstall={() => void run(true)}
          onDecline={() => void run(false)}
          onClose={() => setReading(false)}
        />
      )}
      {reviewing && target && (
        <AssistantUpdateDialog
          assistantId={target.id}
          assistantName={target.name}
          onClose={() => setReviewing(false)}
          submit={async (input) => {
            // Confirming the website's request applies these choices.
            const out = await decide(r, true, {
              answers: { ...input, assistant_id: target.id },
            })
            notify(
              out.failed
                ? { title: `Not done: ${out.message}`, tone: 'warn' }
                : {
                    title: 'Done. The website already shows it.',
                    detail: out.message ?? undefined,
                  },
            )
            return []
          }}
          onDone={() => setReviewing(false)}
        />
      )}
    </div>
  )
}

interface HistoryLine {
  key: string
  at: number
  text: string
  label: string
  ok: boolean
  type: KindFilter
}

function useHistory(filter: KindFilter): HistoryLine[] {
  const decisions = useMarketplaceStore((s) => s.decisions)
  const activity = useMarketplaceStore((s) => s.activity)
  return useMemo(() => {
    const seen = new Set<string>()
    const lines: HistoryLine[] = []
    for (const d of decisions) {
      seen.add(d.key)
      lines.push({
        key: d.key,
        at: d.at,
        text: d.text,
        label: d.label,
        ok: d.outcome === 'accepted' && d.label !== 'Not done',
        type: d.type,
      })
    }
    for (const a of activity) {
      if (seen.has(`action:${a.id}`) || a.status === 'waiting_confirm' || a.status === 'running')
        continue
      lines.push({
        key: `activity:${a.id}`,
        at: (a.decided_at ?? a.created_at) * 1000,
        text: `${a.message || ACTION_WORDS[a.kind] || 'Website action'} (${a.site})`,
        label:
          a.status === 'done'
            ? a.decided_by
              ? 'Confirmed'
              : 'Done by the website'
            : a.status === 'declined'
              ? 'Declined'
              : a.status === 'refused'
                ? 'Refused'
                : 'Failed',
        ok: a.status === 'done',
        type: filterType({ type: 'action', kind: a.kind }),
      })
    }
    return lines.filter((l) => filter === 'all' || l.type === filter).sort((x, y) => y.at - x.at)
  }, [decisions, activity, filter])
}

/**
 * Settings → Marketplace → Requests: one inbox for everything the PeckBoard
 * websites and teams ask of this server. Kept live by the
 * `marketplace-requests` WS event; accepting does it in that step.
 */
export default function MarketplaceRequests() {
  const items = useMarketplaceStore((s) => s.items)
  const dismissed = useMarketplaceStore((s) => s.dismissed)
  const loaded = useMarketplaceStore((s) => s.loaded)
  const error = useMarketplaceStore((s) => s.error)
  const load = useMarketplaceStore((s) => s.load)
  const loadActivity = useMarketplaceStore((s) => s.loadActivity)
  const [view, setView] = useState<View>('waiting')
  const [filter, setFilter] = useState<KindFilter>('all')

  useEffect(() => {
    // Opening the page also reads the teams' join requests once.
    void load(true)
    void loadActivity()
  }, [load, loadActivity])

  const waiting = waitingItems({ items, dismissed })
  const shown = waiting
    .filter(
      (r) => filter === 'all' || filterType(r as { type: RequestType; kind?: string }) === filter,
    )
    .sort((a, b) => requestTime(b) - requestTime(a))
  const history = useHistory(filter)

  return (
    <div className="mk-page" data-testid="marketplace-requests">
      <div className="mk-head">
        <div className="mk-head-text">
          <h2>
            Requests
            <HelpTip
              title="Requests"
              body="When someone signed in as this PeckBoard on skills., assistant. or team.peckboard.com asks for something, or a server asks to join one of your teams, it waits here. Nothing happens until you accept it."
              testId="requests-help"
            />
          </h2>
          <p>
            What the PeckBoard websites and your teams ask of this server. Nothing happens until you
            accept it here. New requests appear the moment they arrive.
          </p>
        </div>
      </div>
      <div className="mk-bar">
        <div className="mk-seg" role="tablist" aria-label="Requests">
          <button
            type="button"
            role="tab"
            aria-selected={view === 'waiting'}
            className={view === 'waiting' ? 'mk-seg-on' : ''}
            onClick={() => setView('waiting')}
            data-testid="requests-tab-waiting"
          >
            Waiting<span className="mk-seg-count">{waiting.length}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={view === 'history'}
            className={view === 'history' ? 'mk-seg-on' : ''}
            onClick={() => setView('history')}
            data-testid="requests-tab-history"
          >
            History
          </button>
        </div>
        <select
          className="mk-select"
          aria-label="Kind of request"
          value={filter}
          onChange={(e) => setFilter(e.target.value as KindFilter)}
          data-testid="requests-filter"
        >
          {KIND_FILTERS.map((k) => (
            <option key={k.id} value={k.id}>
              {k.label}
            </option>
          ))}
        </select>
      </div>
      {error && (
        <div className="form-error" role="alert" data-testid="requests-error">
          <span>Couldn’t read the requests: {error}</span>{' '}
          <button type="button" className="btn-secondary btn-sm" onClick={() => void load(true)}>
            Retry
          </button>
        </div>
      )}
      {view === 'waiting' ? (
        !loaded ? (
          <div className="list-view-empty">Loading…</div>
        ) : shown.length === 0 ? (
          <EmptyState
            title="Nothing waiting"
            body={
              filter === 'all'
                ? 'When someone asks to install something, join a team or sign in as this server, it shows up here straight away.'
                : 'Nothing of this kind is waiting.'
            }
            testId="requests-empty"
          />
        ) : (
          <div className="mk-req-list" data-testid="requests-list">
            {shown.map((r) => (
              <RequestRow key={requestKey(r)} r={r} />
            ))}
          </div>
        )
      ) : history.length === 0 ? (
        <EmptyState
          title="No history yet"
          body="What you accept or decline here, and what the websites did, is listed here."
          testId="requests-history-empty"
        />
      ) : (
        <div className="mk-hist" data-testid="requests-history">
          {history.map((h) => (
            <div key={h.key} className="mk-hist-row">
              <span className="mk-hist-when">{ago(h.at)}</span>
              <span className="mk-hist-text">{h.text}</span>
              <span className={h.ok ? 'mk-ok' : 'mk-no'}>{h.label}</span>
            </div>
          ))}
        </div>
      )}
    </div>
  )
}

import { useCallback, useEffect, useState } from 'react'
import List from '../List'
import EmptyState from '../EmptyState'
import HelpTip from '../HelpTip'
import ConfirmDialog from '../ConfirmDialog'
import RenameModal from '../RenameModal'
import { MenuButton, type MenuItem } from '../Dropdown'
import { copyText } from '../../lib/clipboard'
import {
  ROLE_LABEL,
  canChangeRole,
  canManage,
  canRemove,
  forgetTeam,
  formatWhen,
  getTeams,
  leaveTeam,
  listInvites,
  listRequests,
  refreshTeam,
  refreshTeams,
  removeMember,
  renameTeam,
  setMemberRole,
  withdrawInvite,
  type JoinRequest,
  type Team,
  type TeamInvite,
  type TeamMember,
  type TeamRole,
  type TeamsOverview,
} from '../../store/teams'
import { CreateTeamModal, InviteModal, JoinTeamModal } from './TeamDialogs'
import PublicListing from './PublicListing'
import '../../styles/teams.css'
import '../../styles/marketplace.css'

/** How often a pending join asks whether it was approved. */
const PENDING_POLL_MS = 10_000
const ROLES: TeamRole[] = ['owner', 'admin', 'member']
const noop = () => {}

/**
 * Settings → Marketplace → Teams: link this server with coworkers' servers.
 * A member of a team is a server (identified by its key), not a person. Not
 * the skills "team source", which is a shared git repo of skills.
 *
 * Local state comes from `GET /api/teams`; opening the page asks the team
 * service for news once, and `team-changed` / `team-update` events reload
 * it. Join requests are answered in Requests (`onOpenRequests`).
 */
export default function TeamsSection({ onOpenRequests }: { onOpenRequests?: () => void } = {}) {
  const [overview, setOverview] = useState<TeamsOverview | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [refreshError, setRefreshError] = useState<string | null>(null)
  // Bumped on every team-update so open teams refetch requests and invites.
  const [tick, setTick] = useState(0)
  const [dialog, setDialog] = useState<'create' | 'join' | null>(null)

  const load = useCallback(
    () =>
      getTeams()
        .then((o) => {
          setOverview(o)
          setLoadError(null)
        })
        .catch((e: Error) => setLoadError(e.message)),
    [],
  )

  const refresh = useCallback(() => {
    setRefreshError(null)
    return refreshTeams()
      .catch((e: Error) => setRefreshError(e.message))
      .then(load)
      .then(() => setTick((t) => t + 1))
  }, [load])

  useEffect(() => {
    void load().then(refresh)
  }, [load, refresh])

  useEffect(() => {
    const onUpdate = () => {
      void load()
      setTick((t) => t + 1)
    }
    // `team-changed` (the website gate, join requests read from the team
    // service) and the older `team-update` both reload the page, so there is
    // no Refresh button.
    window.addEventListener('peckboard:team-update', onUpdate)
    window.addEventListener('peckboard:team-changed', onUpdate)
    return () => {
      window.removeEventListener('peckboard:team-update', onUpdate)
      window.removeEventListener('peckboard:team-changed', onUpdate)
    }
  }, [load])

  const teams = overview?.teams ?? []
  const pending = teams.filter((t) => t.state === 'pending')
  const members = teams.filter((t) => t.state === 'member')
  const past = teams.filter((t) => t.state === 'left' || t.state === 'removed')
  // Stable, so a pending team's poll timer isn't reset on every render.
  const reload = useCallback(() => {
    void load()
    setTick((t) => t + 1)
  }, [load])

  return (
    <section className="teams-section mk-page" data-testid="teams-section">
      <div className="mk-head">
        <div className="mk-head-text">
          <h2>
            Teams
            <HelpTip
              title="Teams"
              body="A team links this server with your coworkers' servers. Members share skills, assistant presets and memory. Each member is a server, not a person, and nobody needs an account."
              testId="teams-help"
            />
          </h2>
          <p>
            Servers that share skills, presets and memory with this one. Join requests show up in
            Requests.
          </p>
        </div>
        {teams.length > 0 && (
          <div className="mk-head-actions teams-actions">
            <button
              type="button"
              className="btn-secondary btn-sm"
              onClick={() => setDialog('join')}
              disabled={!overview}
              data-testid="teams-join"
            >
              Join with an invite link
            </button>
            <button
              type="button"
              className="btn-primary btn-sm"
              onClick={() => setDialog('create')}
              disabled={!overview}
              data-testid="teams-create"
            >
              + Create a team
            </button>
          </div>
        )}
      </div>
      {overview && (
        <p className="teams-identity">
          <span>This server&rsquo;s key</span>
          <code className="team-fingerprint" data-testid="teams-fingerprint">
            {overview.server_fingerprint}
          </code>
          <HelpTip
            title="Server key"
            body="Every member of a team is a server, identified by its key. Coworkers see this short form next to this server's name, so they can tell it apart from any other server."
            testId="teams-key-help"
          />
        </p>
      )}
      {loadError && (
        <div className="form-error" role="alert" data-testid="teams-load-error">
          <span>{loadError}</span>{' '}
          <button type="button" className="btn-secondary btn-sm" onClick={() => void load()}>
            Retry
          </button>
        </div>
      )}
      {refreshError && (
        <p className="team-warning" role="alert" data-testid="teams-refresh-error">
          Could not check with the team service: {refreshError}
        </p>
      )}

      {overview && teams.length === 0 && (
        <EmptyState
          title="No teams yet"
          body="A team of servers links this Peckboard with your coworkers' Peckboards. Create one and invite them, or join a team with a link a coworker sent you."
          actionLabel="Create a team"
          onAction={() => setDialog('create')}
          actionTestId="teams-empty-create"
          testId="teams-empty"
        >
          <button
            type="button"
            className="btn-secondary teams-empty-join"
            onClick={() => setDialog('join')}
            data-testid="teams-empty-join"
          >
            Join with an invite link
          </button>
        </EmptyState>
      )}
      {!overview && !loadError && <div className="list-view-empty">Loading…</div>}

      {pending.map((t) => (
        <PendingTeam key={t.id} team={t} onChanged={reload} />
      ))}
      {members.map((t) => (
        <MemberTeam
          key={t.id}
          team={t}
          hubUrl={overview?.hub_url ?? ''}
          tick={tick}
          onChanged={reload}
          onOpenRequests={onOpenRequests}
        />
      ))}
      {past.length > 0 && <PastTeams teams={past} onChanged={reload} />}

      {dialog === 'create' && overview && (
        <CreateTeamModal
          defaultLabel={overview.default_label}
          onClose={() => setDialog(null)}
          onCreated={() => {
            setDialog(null)
            reload()
          }}
        />
      )}
      {dialog === 'join' && overview && (
        <JoinTeamModal
          defaultLabel={overview.default_label}
          onClose={() => setDialog(null)}
          onJoined={() => {
            setDialog(null)
            reload()
          }}
        />
      )}
    </section>
  )
}

/** A join this server asked for: the code to read out, waiting for approval. */
function PendingTeam({ team, onChanged }: { team: Team; onChanged: () => void }) {
  const [checking, setChecking] = useState(false)
  const [cancelling, setCancelling] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const check = useCallback(
    (quiet: boolean) => {
      if (!quiet) {
        setChecking(true)
        setError(null)
      }
      return refreshTeam(team.id)
        .then(onChanged)
        .catch((e: Error) => {
          if (!quiet) setError(e.message)
        })
        .finally(() => {
          if (!quiet) setChecking(false)
        })
    },
    [team.id, onChanged],
  )

  useEffect(() => {
    const id = window.setInterval(() => void check(true), PENDING_POLL_MS)
    return () => window.clearInterval(id)
  }, [check])

  const cancel = () => {
    setCancelling(true)
    setError(null)
    forgetTeam(team.id)
      .then(onChanged)
      .catch((e: Error) => setError(e.message))
      .finally(() => setCancelling(false))
  }

  return (
    <div className="team-card team-card-pending" data-testid="team-pending" data-team-id={team.id}>
      <div className="team-card-head">
        <h4 className="team-card-name" data-testid="team-name">
          {team.name}
        </h4>
        <span className="list-view-tag">Waiting for approval</span>
        {team.from_public_page && (
          <span className="list-view-tag team-public-tag" data-testid="team-pending-public">
            Asked on the public page
          </span>
        )}
      </div>
      <p className="team-code-label">
        {team.from_public_page ? 'Your request code' : 'Your verification code'}
      </p>
      <div
        className={`team-code team-code-large${team.from_public_page ? ' team-code-long' : ''}`}
        data-testid="team-pending-code"
      >
        {team.pending_code ?? '…'}
      </div>
      <p className="team-code-instruction">
        {team.from_public_page
          ? 'You asked to join on the team’s public page. Its owners see this code next to your request; read it to them if they ask who is asking.'
          : 'Read this code to the person who invited you. They approve the request once it matches.'}
      </p>
      {team.last_error && (
        <p className="team-warning" role="alert" data-testid="team-last-error">
          {team.last_error}
        </p>
      )}
      {error && (
        <p className="form-error" role="alert" data-testid="team-pending-error">
          {error}
        </p>
      )}
      <div className="team-card-actions">
        <button
          type="button"
          className="btn-secondary btn-sm"
          onClick={cancel}
          disabled={cancelling || checking}
          data-testid="team-pending-cancel"
        >
          {cancelling ? 'Cancelling…' : 'Cancel request'}
        </button>
        <button
          type="button"
          className="btn-primary btn-sm"
          onClick={() => void check(false)}
          disabled={checking || cancelling}
          data-testid="team-pending-check"
        >
          {checking ? 'Checking…' : 'Check again'}
        </button>
      </div>
    </div>
  )
}

/** A team this server is in: members, its public listing, and for
 *  owners/admins invites. Join requests are answered in Marketplace →
 *  Requests; a callout here says how many wait. */
function MemberTeam({
  team,
  hubUrl,
  tick,
  onChanged,
  onOpenRequests,
}: {
  team: Team
  hubUrl: string
  tick: number
  onChanged: () => void
  onOpenRequests?: () => void
}) {
  const manager = canManage(team.role)
  const owners = team.members.filter((m) => m.role === 'owner').length
  const [invites, setInvites] = useState<TeamInvite[]>([])
  const [requests, setRequests] = useState<JoinRequest[] | null>(null)
  const [requestsError, setRequestsError] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [inviting, setInviting] = useState(false)
  const [renaming, setRenaming] = useState(false)
  const [leaving, setLeaving] = useState(false)
  const [removing, setRemoving] = useState<TeamMember | null>(null)
  const [busy, setBusy] = useState(false)
  const [dialogError, setDialogError] = useState<string | null>(null)

  const loadExtras = useCallback(() => {
    if (!manager) return
    listInvites(team.id)
      .then(setInvites)
      .catch(() => setInvites([]))
    listRequests(team.id)
      .then((r) => {
        setRequests(r)
        setRequestsError(null)
      })
      .catch((e: Error) => setRequestsError(e.message))
  }, [team.id, manager])

  useEffect(() => {
    loadExtras()
  }, [loadExtras, tick])

  /** Run a dialog action: keep the dialog open with the error on failure. */
  const runDialog = (p: Promise<unknown>, close: () => void) => {
    setBusy(true)
    setDialogError(null)
    p.then(() => {
      close()
      onChanged()
    })
      .catch((e: Error) => setDialogError(e.message))
      .finally(() => setBusy(false))
  }

  const changeRole = (m: TeamMember, role: TeamRole) => {
    if (role === m.role) return
    setActionError(null)
    setMemberRole(team.id, m.key, role)
      .then(onChanged)
      .catch((e: Error) => setActionError(e.message))
  }

  const memberMenu = (m: TeamMember): MenuItem[] => [
    {
      label: 'Role',
      hint: ROLE_LABEL[m.role],
      hidden: !canChangeRole(team.role, m, owners),
      testId: 'team-member-role',
      submenu: ROLES.map((r) => ({
        label: ROLE_LABEL[r],
        active: r === m.role,
        onSelect: () => changeRole(m, r),
        testId: `team-member-role-${r}`,
      })),
    },
    {
      label: 'Remove from team',
      danger: true,
      hidden: !canRemove(team.role, m),
      onSelect: () => setRemoving(m),
      testId: 'team-member-remove',
    },
  ]

  const teamMenu: MenuItem[] = [
    {
      label: 'Rename',
      hidden: team.role !== 'owner',
      onSelect: () => setRenaming(true),
      testId: 'team-rename',
    },
    { divider: true, hidden: team.role !== 'owner' },
    { label: 'Leave team', danger: true, onSelect: () => setLeaving(true), testId: 'team-leave' },
  ]

  const withdraw = (inv: TeamInvite) => {
    setActionError(null)
    withdrawInvite(team.id, inv.invite_id)
      .then(loadExtras)
      .catch((e: Error) => setActionError(e.message))
  }

  return (
    <div className="team-card" data-testid="team-card" data-team-id={team.id}>
      <div className="team-card-head">
        <h4 className="team-card-name" data-testid="team-name">
          {team.name}
        </h4>
        {team.role && (
          <span className="list-view-tag" data-testid="team-role">
            You are {ROLE_LABEL[team.role].toLowerCase()}
          </span>
        )}
        <span className="team-card-spacer" />
        <MenuButton items={teamMenu} ariaLabel="Team menu" testId="team-menu" />
      </div>
      {team.last_error && (
        <p className="team-warning" role="alert" data-testid="team-last-error">
          {team.last_error}
        </p>
      )}
      {actionError && (
        <p className="form-error" role="alert" data-testid="team-action-error">
          {actionError}
        </p>
      )}

      {manager && requestsError && (
        <p className="team-warning" role="alert" data-testid="team-requests-error">
          {requestsError}
        </p>
      )}
      {manager && requests && requests.length > 0 && (
        <div className="mk-callout" data-testid="team-requests-callout">
          <span>
            {requests.length === 1
              ? '1 join request waiting'
              : `${requests.length} join requests waiting`}
          </span>
          {onOpenRequests && (
            <button type="button" onClick={onOpenRequests} data-testid="team-requests-review">
              Review in Requests →
            </button>
          )}
        </div>
      )}

      <div className="team-block">
        <div className="team-block-head">
          <h5>
            Members <span className="team-muted">({team.members.length})</span>
          </h5>
        </div>
        <div data-testid="team-members">
          <List<TeamMember>
            items={team.members}
            getKey={(m) => m.key}
            bodyClassName="list-view-rows"
            onActivate={noop}
            getMenuItems={memberMenu}
            renderItem={(m) => (
              <>
                <span className="list-view-name" data-testid="team-member-name">
                  {m.label}
                </span>
                <span className="list-view-meta">
                  {m.is_self && (
                    <span className="list-view-tag team-self-tag" data-testid="team-member-self">
                      This server
                    </span>
                  )}
                  <span className="list-view-tag" data-testid="team-member-role-tag">
                    {ROLE_LABEL[m.role]}
                  </span>
                  <code className="team-fingerprint" title={m.key}>
                    {m.fingerprint}
                  </code>
                </span>
              </>
            )}
          />
        </div>
      </div>

      {manager && (
        <div className="team-block">
          <div className="team-block-head">
            <h5>Invites</h5>
            <button
              type="button"
              className="btn-primary btn-sm"
              onClick={() => setInviting(true)}
              data-testid="team-invite"
            >
              Invite a server
            </button>
          </div>
          {invites.length === 0 ? (
            <p className="form-hint">No open invites.</p>
          ) : (
            <div data-testid="team-invites">
              <List<TeamInvite>
                items={invites}
                getKey={(i) => i.invite_id}
                bodyClassName="list-view-rows"
                onActivate={(i) => void copyText(i.link)}
                getMenuItems={(i) => [
                  { label: 'Copy link', onSelect: () => void copyText(i.link) },
                  { divider: true },
                  {
                    label: 'Withdraw',
                    danger: true,
                    onSelect: () => withdraw(i),
                    testId: 'team-invite-withdraw',
                  },
                ]}
                renderItem={(i) => (
                  <>
                    <span className="list-view-name">Invite link</span>
                    <span className="list-view-meta">
                      <span>Made {formatWhen(i.created_at)}</span>
                      <span>Expires {formatWhen(i.expires_at)}</span>
                    </span>
                  </>
                )}
              />
              <p className="form-hint">Click an invite to copy its link again.</p>
            </div>
          )}
        </div>
      )}

      <PublicListing team={team} hubUrl={hubUrl} tick={tick} />

      {inviting && (
        <InviteModal
          teamId={team.id}
          teamName={team.name}
          onClose={() => setInviting(false)}
          onCreated={loadExtras}
        />
      )}
      {renaming && (
        <RenameModal
          title="Rename team"
          label="Team name"
          initialValue={team.name}
          onSubmit={(name) => renameTeam(team.id, name).then(onChanged)}
          onClose={() => setRenaming(false)}
        />
      )}
      {leaving && (
        <ConfirmDialog
          title="Leave team"
          message={`This server leaves "${team.name}". To come back, it needs a new invite.`}
          confirmLabel="Leave team"
          danger
          busy={busy}
          busyLabel="Leaving…"
          error={dialogError}
          testId="team-leave-confirm"
          onConfirm={() => runDialog(leaveTeam(team.id), () => setLeaving(false))}
          onCancel={() => {
            if (busy) return
            setLeaving(false)
            setDialogError(null)
          }}
        />
      )}
      {removing && (
        <ConfirmDialog
          title="Remove server"
          message={`Remove "${removing.label}" from "${team.name}"? It needs a new invite to come back.`}
          confirmLabel="Remove"
          danger
          busy={busy}
          busyLabel="Removing…"
          error={dialogError}
          testId="team-remove-confirm"
          onConfirm={() => runDialog(removeMember(team.id, removing.key), () => setRemoving(null))}
          onCancel={() => {
            if (busy) return
            setRemoving(null)
            setDialogError(null)
          }}
        />
      )}
    </div>
  )
}

/** Teams this server left or was removed from. */
function PastTeams({ teams, onChanged }: { teams: Team[]; onChanged: () => void }) {
  const [error, setError] = useState<string | null>(null)
  const forget = (t: Team) => {
    setError(null)
    forgetTeam(t.id)
      .then(onChanged)
      .catch((e: Error) => setError(e.message))
  }
  return (
    <div className="team-block team-past" data-testid="teams-past">
      <div className="team-block-head">
        <h5>No longer a member</h5>
      </div>
      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
      <List<Team>
        items={teams}
        getKey={(t) => t.id}
        bodyClassName="list-view-rows"
        onActivate={noop}
        getMenuItems={(t) => [
          {
            label: 'Remove from list',
            danger: true,
            onSelect: () => forget(t),
            testId: 'team-forget',
          },
        ]}
        renderItem={(t) => (
          <>
            <span className="list-view-name team-muted">{t.name}</span>
            <span className="list-view-meta">
              <span>
                {t.last_error ||
                  (t.state === 'left'
                    ? 'This server left the team.'
                    : 'This server was removed from the team.')}
              </span>
            </span>
          </>
        )}
      />
    </div>
  )
}

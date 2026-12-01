import { useCallback, useEffect, useState, type FormEvent } from 'react'
import FieldError from '../FieldError'
import {
  formatWhen,
  getListing,
  hubHost,
  listingTextError,
  setListing,
  type Team,
  type TeamListing,
} from '../../store/teams'

/**
 * A team's public listing on the team service (team.peckboard.com). Owners
 * list the team with a public name and a one-line description, change that
 * text, or unlist it; every other member sees whether it is listed. Whether
 * it counts as listed is decided by this server against its own verified
 * copy of the team history (`GET /api/teams/:id/listing`).
 */
export default function PublicListing({
  team,
  hubUrl,
  tick,
}: {
  team: Team
  hubUrl: string
  tick: number
}) {
  const host = hubHost(hubUrl)
  const [listing, setListingState] = useState<TeamListing | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [draftListed, setDraftListed] = useState(false)
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [touched, setTouched] = useState(false)
  const [busy, setBusy] = useState<'save' | 'unlist' | null>(null)
  const [saveError, setSaveError] = useState<string | null>(null)

  const load = useCallback(
    () =>
      getListing(team.id)
        .then((l) => {
          setListingState(l)
          setLoadError(null)
        })
        .catch((e: Error) => setLoadError(e.message)),
    [team.id],
  )

  useEffect(() => {
    void load()
  }, [load, tick])

  // A new stored state resets the form (adjusted during render, not in an
  // effect); a reload with the same state keeps whatever the owner is typing.
  const storedListed = listing?.listed ?? false
  const storedName = listing?.name ?? ''
  const storedDescription = listing?.description ?? ''
  const maxName = listing?.max_name ?? 60
  const maxDescription = listing?.max_description ?? 200
  const storedKey = listing ? JSON.stringify([storedListed, storedName, storedDescription]) : ''
  const [syncedKey, setSyncedKey] = useState('')
  if (storedKey !== syncedKey) {
    setSyncedKey(storedKey)
    setDraftListed(storedListed)
    setName(storedListed ? storedName : [...team.name].slice(0, maxName).join(''))
    setDescription(storedDescription)
    setTouched(false)
  }

  const nameErr = listingTextError(name, 'a public name', maxName, true)
  const descriptionErr = listingTextError(description, 'the description', maxDescription, false)
  const unchanged =
    storedListed && name.trim() === storedName && description.trim() === storedDescription
  const reason = nameErr || descriptionErr || (unchanged ? 'No changes to save.' : '')

  const save = (e: FormEvent) => {
    e.preventDefault()
    setTouched(true)
    if (!draftListed) {
      if (!storedListed) return
      setBusy('unlist')
    } else {
      if (reason) return
      setBusy('save')
    }
    setSaveError(null)
    setListing(
      team.id,
      draftListed
        ? { listed: true, name: name.trim(), description: description.trim() }
        : { listed: false },
    )
      .then((l) => {
        setListingState(l)
        setLoadError(null)
      })
      .catch((err: Error) => setSaveError(err.message))
      .finally(() => setBusy(null))
  }

  const listed = listing?.listed ?? false
  const tag = !listing ? null : listed ? 'Listed' : 'Not listed'

  return (
    <div className="team-block team-listing" data-testid="team-listing">
      <div className="team-block-head">
        <h5>Public listing</h5>
        {tag && (
          <span
            className={`list-view-tag${listed ? ' team-listing-on' : ''}`}
            data-testid="team-listing-state"
          >
            {tag}
          </span>
        )}
      </div>
      <p className="form-hint team-listing-what">
        Listing shows the public name, the description and the number of members on {host}, where
        anyone signed in with a PeckBoard can ask to join. Who the members are and anything the team
        shares stay private, and nobody joins unless an owner or admin approves the request here.
      </p>
      {loadError && (
        <p className="team-warning" role="alert" data-testid="team-listing-load-error">
          Could not check the listing: {loadError}{' '}
          <button type="button" className="btn-secondary btn-sm" onClick={() => void load()}>
            Retry
          </button>
        </p>
      )}
      {!listing && !loadError && <p className="form-hint">Checking…</p>}

      {listing && !listing.can_edit && (
        <p className="team-listing-status" data-testid="team-listing-status">
          {listed ? (
            <>
              Listed on {host} as <strong>{listing.name}</strong>
              {listing.listed_by ? ` by ${listing.listed_by}` : ''}. Only an owner can change it.
            </>
          ) : (
            <>Not listed publicly. Only an owner can list it.</>
          )}
        </p>
      )}

      {listing?.can_edit && (
        <form onSubmit={save} className="team-listing-form" noValidate>
          <label className="settings-row settings-row-toggle">
            <input
              type="checkbox"
              role="switch"
              checked={draftListed}
              disabled={busy !== null}
              onChange={(e) => {
                setDraftListed(e.target.checked)
                setSaveError(null)
              }}
              data-testid="team-listing-toggle"
            />
            <span className="settings-label">List this team on {host}</span>
          </label>
          {draftListed && (
            <>
              <div className="form-field">
                <label className="form-label" htmlFor={`team-listing-name-${team.id}`}>
                  Public name
                </label>
                <input
                  id={`team-listing-name-${team.id}`}
                  className="form-input"
                  value={name}
                  onChange={(e) => {
                    setName(e.target.value)
                    setTouched(true)
                  }}
                  onBlur={() => setTouched(true)}
                  disabled={busy !== null}
                  data-testid="team-listing-name"
                />
                <p className="form-hint team-listing-count">
                  {[...name.trim()].length} / {maxName}
                </p>
                <FieldError message={touched ? nameErr : ''} testId="team-listing-name-error" />
              </div>
              <div className="form-field">
                <label className="form-label" htmlFor={`team-listing-description-${team.id}`}>
                  Description <span className="team-muted">(optional, one line)</span>
                </label>
                <input
                  id={`team-listing-description-${team.id}`}
                  className="form-input"
                  value={description}
                  onChange={(e) => setDescription(e.target.value)}
                  onBlur={() => setTouched(true)}
                  disabled={busy !== null}
                  placeholder="What the team does, in a sentence"
                  data-testid="team-listing-description"
                />
                <p className="form-hint team-listing-count">
                  {[...description.trim()].length} / {maxDescription}
                </p>
                <FieldError message={descriptionErr} testId="team-listing-description-error" />
              </div>
            </>
          )}
          {saveError && (
            <p className="form-error" role="alert" data-testid="team-listing-error">
              {saveError}
            </p>
          )}
          {(draftListed || storedListed) && (
            <div className="form-actions">
              {draftListed && reason && (
                <span className="form-actions-reason" data-testid="team-listing-reason">
                  {reason}
                </span>
              )}
              {draftListed ? (
                <button
                  type="submit"
                  className="btn-primary btn-sm"
                  disabled={busy !== null || !!reason}
                  data-testid="team-listing-save"
                >
                  {busy === 'save' ? 'Saving…' : storedListed ? 'Save changes' : 'List team'}
                </button>
              ) : (
                <button
                  type="submit"
                  className="btn-secondary btn-sm"
                  disabled={busy !== null}
                  data-testid="team-listing-unlist"
                >
                  {busy === 'unlist' ? 'Unlisting…' : 'Unlist team'}
                </button>
              )}
            </div>
          )}
        </form>
      )}

      {listing && listed && (
        <p className="team-listing-link">
          <a
            href={listing.public_url}
            target="_blank"
            rel="noopener noreferrer"
            data-testid="team-listing-link"
          >
            See the public page
          </a>
          {listing.listed_at && (
            <span className="team-muted"> · listed {formatWhen(listing.listed_at)}</span>
          )}
        </p>
      )}
      {listing && listed && !listing.shown && (
        <p className="team-warning" role="alert" data-testid="team-listing-hidden">
          {host} is not showing this team right now, so nobody can find it there.
        </p>
      )}
    </div>
  )
}

import { useCallback, useEffect, useRef, useState } from 'react'
import Modal from './Modal'
import { capabilityText, fetchAudit, type AuditEntry } from '../utils/pluginCapabilities'

type Filter = 'all' | 'allowed' | 'denied'

const PAGE = 50

/**
 * One plugin's audit log (`GET /api/plugins/{id}/audit`), newest first:
 * every refused call, and every allowed network, program, SSH, path and
 * session-control call. Filter by outcome; "Load older" pages with the
 * server's `next_before` cursor. Admins only (the route is admin-only).
 */
export default function PluginAuditModal({
  pluginId,
  onClose,
}: {
  pluginId: string
  onClose: () => void
}) {
  const [filter, setFilter] = useState<Filter>('all')
  const [entries, setEntries] = useState<AuditEntry[]>([])
  const [next, setNext] = useState<number | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  // Generation of the newest request: an answer to an older one (a "Load
  // older" still in flight when the filter changes) is dropped, so pages of
  // two filters never mix.
  const generation = useRef(0)

  /** Fetch one page and apply it; the caller sets `loading` first. */
  const load = useCallback(
    (before: number | null, replace: boolean) => {
      const gen = ++generation.current
      const stale = () => gen !== generation.current
      return fetchAudit(pluginId, {
        before,
        outcome: filter === 'all' ? null : filter,
        limit: PAGE,
      })
        .then((page) => {
          if (stale()) return
          setError(null)
          setEntries((prev) => (replace ? page.entries : [...prev, ...page.entries]))
          setNext(page.next_before)
        })
        .catch((e: unknown) => {
          if (!stale()) setError(e instanceof Error ? e.message : 'network error')
        })
        .finally(() => {
          if (!stale()) setLoading(false)
        })
    },
    [pluginId, filter],
  )
  /** From an event handler: show loading, then fetch. */
  const reload = (before: number | null, replace: boolean) => {
    setLoading(true)
    void load(before, replace)
  }

  // First page, and again whenever the filter changes (the handler that
  // changes it has already set `loading` and cleared the list). The new
  // request makes every one still in flight stale.
  useEffect(() => {
    void load(null, true)
  }, [load])
  return (
    <Modal
      onClose={onClose}
      maxWidth={720}
      className="plugin-audit-modal"
      data-testid="plugin-audit"
    >
      <header className="plugin-details-head">
        <h2>Audit Log: {pluginId}</h2>
      </header>
      <div className="plugin-audit-toolbar">
        <label className="plugin-audit-filter">
          <span>Show</span>
          <select
            value={filter}
            data-testid="plugin-audit-filter"
            onChange={(e) => {
              setLoading(true)
              setEntries([])
              setNext(null)
              setFilter(e.target.value as Filter)
            }}
          >
            <option value="all">Everything</option>
            <option value="denied">Refused only</option>
            <option value="allowed">Allowed only</option>
          </select>
        </label>
        <button
          type="button"
          className="btn-secondary"
          data-testid="plugin-audit-refresh"
          disabled={loading}
          onClick={() => reload(null, true)}
        >
          Refresh
        </button>
      </div>
      {error && (
        <p className="plugin-card-error" role="alert" data-testid="plugin-audit-error">
          {error}
        </p>
      )}
      {!error && !loading && entries.length === 0 && (
        <p className="settings-loading" data-testid="plugin-audit-empty">
          {filter === 'denied'
            ? 'Nothing refused.'
            : filter === 'allowed'
              ? 'No recorded calls.'
              : 'Nothing recorded yet.'}
        </p>
      )}
      {entries.length > 0 && (
        <ol className="plugin-audit-list" data-testid="plugin-audit-list">
          {entries.map((e) => (
            <li
              key={e.id}
              className={`plugin-audit-entry plugin-audit-entry--${e.outcome}`}
              data-testid="plugin-audit-entry"
              data-outcome={e.outcome}
            >
              <div className="plugin-audit-line">
                <span
                  className={`plugin-badge plugin-badge--${e.outcome === 'denied' ? 'refused' : 'allowed'}`}
                >
                  {e.outcome === 'denied' ? 'Refused' : 'Allowed'}
                </span>
                <span className="plugin-audit-what">
                  {e.capability ? capabilityText(e.capability).title : e.import}
                </span>
                <time className="plugin-audit-time" dateTime={new Date(e.at_ms).toISOString()}>
                  {new Date(e.at_ms).toLocaleString()}
                </time>
                {e.count > 1 && (
                  <span className="plugin-audit-repeat" data-testid="plugin-audit-repeat">
                    ×{e.count}
                    {e.last_at_ms != null && (
                      <>
                        , last{' '}
                        <time dateTime={new Date(e.last_at_ms).toISOString()}>
                          {new Date(e.last_at_ms).toLocaleString()}
                        </time>
                      </>
                    )}
                  </span>
                )}
              </div>
              {e.detail && <div className="plugin-audit-detail">{e.detail}</div>}
              <div className="plugin-audit-meta">
                <code>{e.import}</code>
                {e.hook && (
                  <>
                    {' '}
                    during <code>{e.hook}</code>
                  </>
                )}
              </div>
            </li>
          ))}
        </ol>
      )}
      {loading && <p className="settings-loading">Loading…</p>}
      <div className="form-actions">
        {next != null && (
          <button
            type="button"
            className="btn-secondary"
            data-testid="plugin-audit-more"
            disabled={loading}
            onClick={() => reload(next, false)}
          >
            Load older
          </button>
        )}
        <button type="button" className="btn-secondary" onClick={onClose}>
          Close
        </button>
      </div>
    </Modal>
  )
}

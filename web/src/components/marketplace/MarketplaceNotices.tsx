import { useEffect, useState } from 'react'
import { useMarketplaceStore, type Notice } from '../../store/marketplace'
import '../../styles/marketplace.css'

function NoticeRow({ n }: { n: Notice }) {
  const dismiss = useMarketplaceStore((s) => s.dismissNotice)
  const notify = useMarketplaceStore((s) => s.notify)
  const [busy, setBusy] = useState(false)
  const act = async () => {
    if (!n.onAction) return
    setBusy(true)
    try {
      await n.onAction()
      dismiss(n.id)
    } catch (e) {
      dismiss(n.id)
      notify({ title: e instanceof Error ? e.message : String(e), tone: 'warn' })
    } finally {
      setBusy(false)
    }
  }
  return (
    <div
      className={`mk-notice${n.tone === 'warn' ? ' mk-notice--warn' : ''}`}
      role="status"
      data-testid="marketplace-notice"
    >
      <div className="mk-notice-body">
        <b>{n.title}</b>
        {n.detail && <div className="mk-notice-detail">{n.detail}</div>}
      </div>
      {n.actionLabel && n.onAction && (
        <button
          type="button"
          className="btn-secondary btn-sm"
          onClick={() => void act()}
          disabled={busy}
          data-testid="marketplace-notice-action"
        >
          {n.actionLabel}
        </button>
      )}
      <button
        type="button"
        className="mk-notice-x"
        aria-label="Dismiss"
        onClick={() => dismiss(n.id)}
      >
        ×
      </button>
    </div>
  )
}

/**
 * The notices for Marketplace events, bottom right, on every page: a new
 * request arrived, a website made a change directly (with Undo where that is
 * cheap), a request was accepted here. Mounted once in App for admins.
 */
export default function MarketplaceNotices() {
  const notices = useMarketplaceStore((s) => s.notices)
  const load = useMarketplaceStore((s) => s.load)
  // Read the list once so the first `marketplace-requests` event after this
  // can tell which requests are new.
  useEffect(() => {
    void load()
  }, [load])
  if (notices.length === 0) return null
  return (
    <div className="mk-notices" aria-live="polite">
      {notices.map((n) => (
        <NoticeRow key={n.id} n={n} />
      ))}
    </div>
  )
}

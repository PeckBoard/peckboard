/** Small building blocks shared by the viewers. */
import { useState, type ReactNode } from 'react'
import { copyText } from '../../../lib/clipboard'
import { Icon } from '../FilesIcons'
import { VIcon } from './ViewerIcons'

/** A one-line notice above a viewer body (`warn` for size limits). */
export function Note({
  icon = 'info',
  warn,
  children,
  actions,
  testId,
}: {
  icon?: string
  warn?: boolean
  children: ReactNode
  actions?: ReactNode
  testId?: string
}) {
  return (
    <div className={`fbv-note${warn ? ' fbv-warn' : ''}`} data-testid={testId}>
      <VIcon name={warn ? 'warn' : icon} />
      <span>{children}</span>
      {actions && (
        <>
          <span className="fbv-sp" />
          {actions}
        </>
      )}
    </div>
  )
}

/** The toolbar row under the header (language pill, counts, Copy). */
export function Bar({ children }: { children: ReactNode }) {
  return <div className="fbv-bar">{children}</div>
}

export function CopyButton({ text, label = 'Copy' }: { text: string; label?: string }) {
  const [state, setState] = useState<'idle' | 'ok' | 'fail'>('idle')
  return (
    <button
      type="button"
      className="fb-btn fb-btn-sm"
      onClick={() => {
        void copyText(text).then((ok) => {
          setState(ok ? 'ok' : 'fail')
          setTimeout(() => setState('idle'), 1500)
        })
      }}
    >
      <Icon name="copy" />
      {state === 'ok' ? 'Copied' : state === 'fail' ? 'Copy failed' : label}
    </button>
  )
}

export function DownloadButton({
  onDownload,
  label = 'Download',
  primary,
}: {
  onDownload: () => void
  label?: string
  primary?: boolean
}) {
  return (
    <button
      type="button"
      className={`fb-btn fb-btn-sm${primary ? ' fb-btn-primary' : ''}`}
      onClick={onDownload}
    >
      <VIcon name="download" />
      {label}
    </button>
  )
}

/** Centered loading / error state of a viewer body. */
export function ViewerState({
  kind,
  children,
  action,
}: {
  kind: 'loading' | 'error' | 'empty'
  children?: ReactNode
  action?: ReactNode
}) {
  return (
    <div className={`fbv-state fbv-state-${kind}`} role={kind === 'error' ? 'alert' : undefined}>
      {kind === 'loading' ? (
        <span className="loading-spinner" aria-label="Loading" />
      ) : (
        <VIcon name={kind === 'error' ? 'warn' : 'info'} />
      )}
      {children && <p>{children}</p>}
      {action}
    </div>
  )
}

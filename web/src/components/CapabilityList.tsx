import { capabilityText, sortCapabilities } from '../utils/pluginCapabilities'

/**
 * Read-only list of capability ids in plain words (a bold title over a
 * muted description), keyed by `data-capability`. Used where a plugin's
 * capabilities are shown without deciding them (registry details); the
 * consent dialog renders its own editable rows. An unknown id is shown as
 * itself, never hidden.
 */
export default function CapabilityList({
  capabilities,
  title,
  testId,
}: {
  capabilities: string[]
  title?: string
  testId?: string
}) {
  if (capabilities.length === 0) return null
  return (
    <div className="plugin-permissions" data-testid={testId}>
      {title && <div className="plugin-section-title">{title}</div>}
      <ul className="plugin-hook-list">
        {sortCapabilities(capabilities).map((c) => {
          const { title: label, description } = capabilityText(c)
          return (
            <li key={c} className="plugin-hook" data-capability={c}>
              <span className="plugin-hook-label">{label}</span>
              <span className="plugin-hook-desc">{description}</span>
            </li>
          )
        })}
      </ul>
    </div>
  )
}

/** The hook ids a plugin subscribes to, as code chips. */
export function HookIds({ hooks, title }: { hooks: string[]; title?: string }) {
  if (hooks.length === 0) return null
  return (
    <div className="plugin-permissions">
      {title && <div className="plugin-section-title">{title}</div>}
      <ul className="consent-code-list">
        {hooks.map((h) => (
          <li key={h} data-hook={h}>
            <code>{h}</code>
          </li>
        ))}
      </ul>
    </div>
  )
}

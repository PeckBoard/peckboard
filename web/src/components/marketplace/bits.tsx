/** The request-kind icon used by Settings → Marketplace → Requests. */

type IconName = 'install' | 'team' | 'sign' | 'danger' | 'action'

const PATHS: Record<IconName, string> = {
  install: 'M8 2.5v7.5M4.75 7 8 10.25 11.25 7M3 13.25h10',
  team: 'M5.5 7.25a2.25 2.25 0 1 0 0-4.5 2.25 2.25 0 0 0 0 4.5ZM1.75 13.25a3.75 3.75 0 0 1 7.5 0M10.75 3a2.25 2.25 0 0 1 0 4.25M11.5 9.6a3.75 3.75 0 0 1 2.75 3.65',
  sign: 'M3.25 8.25 6.5 11.5l6.25-7',
  danger: 'M2.75 4.5h10.5M6.25 4.5V3h3.5v1.5M4.25 4.5l.6 8.5h6.3l.6-8.5',
  action: 'M2.5 3.5h11v7h-6l-3 2.5v-2.5h-2z',
}

/** The row icon of a request kind (16 px stroke, the app's icon style). */
export function MkIcon({ name }: { name: IconName }) {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <path d={PATHS[name]} />
    </svg>
  )
}

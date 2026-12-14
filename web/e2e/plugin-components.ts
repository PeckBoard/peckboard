import { existsSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

/**
 * Component plugins the e2e server runs with, and where their built files
 * live. `playwright.config.ts` copies each built `peck-plugins/<id>/dist/<id>.wasm`
 * into the server's `plugins/components/` before boot, and `global-setup.ts`
 * grants each one everything it requests. `session-control` is not listed:
 * the server embeds it and runs it without a grant.
 */
export const STAGED_COMPONENTS = [
  'chicken-coop',
  'app-manager',
  'project-planner',
  'pr-review',
  'ui-gauge',
  'ssh-fleet',
] as const

export type StagedComponent = (typeof STAGED_COMPONENTS)[number]

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..')

/** `peck-plugins/<id>/dist/<id>.wasm` in this checkout. */
export function componentPath(id: string): string {
  return path.join(repoRoot, 'peck-plugins', id, 'dist', `${id}.wasm`)
}

/**
 * Why a spec that needs component `id` must skip, or `null` when the
 * component is built. Use as `test.skip(componentMissing(id) !== null, componentMissing(id) ?? '')`.
 */
export function componentMissing(id: string): string | null {
  if (existsSync(componentPath(id))) return null
  // ui-gauge is the one Rust component here; the rest are TypeScript.
  const build =
    id === 'ui-gauge'
      ? `peck-plugins/${id}/build.sh (needs wasm32-wasip2 and peck-plugin)`
      : `cd peck-plugins/${id} && npm ci && npm run build`
  return `${id} component not built (peck-plugins/${id}/dist/${id}.wasm missing) — build it: ${build}`
}

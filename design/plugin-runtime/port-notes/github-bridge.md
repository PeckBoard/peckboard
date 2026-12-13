# Port Notes: `github-bridge` (B4)

Base: `PeckBoard/github-bridge` `c14e3b5` (0.2.0, Extism js-pdk). Port on `component-port` `d05e16d`, version 1.0.0, backend QuickJS (default; no engine limitation hit).

## Manifest

| Field                     | Value                                                                                | Why                                                                                                                                                                                                                                                                                                                       |
| ------------------------- | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`            | `store`                                                                              | `store_put` / `get` / `list`: collections `mappings`, `pr_links`, `pr_cache` (old `data_store`)                                                                                                                                                                                                                           |
|                           | `settings`                                                                           | `get_plugin_setting`: `repo`, `project_id`, `label_filter`, `auto_close_on_done`, `import_step`, `github_api_base`                                                                                                                                                                                                        |
|                           | `secrets`                                                                            | `github_token` (`secret: true`), sent as the Bearer header                                                                                                                                                                                                                                                                |
|                           | `http`                                                                               | GitHub REST API (old `http_request`, which had no host list)                                                                                                                                                                                                                                                              |
|                           | `cards`                                                                              | `create_card` (import), `update_card` (sync pulls title / body), `list_cards` (sync step, PR feed card titles); hook `card.step.after` (old `cards_write`)                                                                                                                                                                |
|                           | `user-authority`                                                                     | core serves `http.request.authed` routes only to a plugin granted it (`PluginManager::serve_http_authed`); the PRs & CI feed (old `user_authority`)                                                                                                                                                                       |
| `network.hosts`           | `api.github.com`                                                                     | the default API base; core does not apply a setting's manifest default to an origin grant (`setting_value` reads only the stored value), so the unset default needs its host                                                                                                                                              |
| `network.origin_settings` | `github_api_base`                                                                    | GitHub Enterprise Server (the setting's documented use). Not secret, not `plugin_writable` (manifest rule); only the operator can change it                                                                                                                                                                               |
| `network.lan`, `loopback` | `true`, `true`                                                                       | a GitHub Enterprise Server on a private address or on this machine (the setting's description says "or tests"); host patterns are checked first, so they only open `api.github.com` and the configured origin. The operator can drop both. Unpredicted by the inventory, which listed only `api.github.com` + the setting |
| `secrets`                 | `github_token`                                                                       | the only secret                                                                                                                                                                                                                                                                                                           |
| `hooks`                   | `mcp.tool.invoke`, `card.step.after`, `http.request.authed`                          | unchanged                                                                                                                                                                                                                                                                                                                 |
| `routes.authed`           | `GET /api/plugin-ui/github-bridge/prs`, `POST …/refresh`                             | the dashboard PRs & CI widget feed (old `ui_routes`); already under the plugin's own prefix                                                                                                                                                                                                                               |
| `deadline_secs`           | 120                                                                                  | old `call_timeout_secs: 120` (a refresh makes up to 4 GitHub calls per open PR)                                                                                                                                                                                                                                           |
| `concurrency`             | 1                                                                                    | today's value (default)                                                                                                                                                                                                                                                                                                   |
| `mcp_tools`               | `gh_import_issues`, `gh_sync_card`, `gh_link_pr`, `gh_status`                        | unchanged names, descriptions and schemas                                                                                                                                                                                                                                                                                 |
| settings                  | 7, ids unchanged (`key` → `id`, `title` → `label`); kinds `string`, `boolean`, `url` | unchanged defaults                                                                                                                                                                                                                                                                                                        |
| `ui`                      | none                                                                                 | no page                                                                                                                                                                                                                                                                                                                   |

Not requested: `projects` — the old `src/host.ts` declared `list_projects`, but nothing called it (removed).

## Deviations From 0.2.0 (Release Notes)

- An ungranted `github_token` (operator dropped the secret) no longer fails the call: the tools return `{"error": "github_token cannot be read (denied: …); grant the secret to github-bridge in Settings → Plugins"}`, `gh_status` reports `configured: false` with `token_error`, the hook logs and skips, the PR feed answers `configured: false`.
- GitHub is reachable only at `api.github.com` and the origin in `github_api_base`; a token can no longer be sent elsewhere. Redirects are re-checked and credentials are dropped on cross-origin redirects (core broker).
- `github_api_base` and the token are written only through Settings (they always were; the plugin had no configure tool).
- Default call deadline stays 120 s.

## State Audit

No module-level mutable state: `src/tools.ts` holds the constant `TERMINAL_STEPS` set, `src/prs.ts` constants (collection names, TTL, `MAX_PRS`); the PR cache lives in the store (`pr_cache`), not in memory. `concurrency` stays 1. Raising it would need care only for the read-modify-write of `mappings` / `pr_links` (no leases), which is why it stays.

## Stored Data

Collections and shapes unchanged: `mappings` (key = issue number, `{issue_number, card_id, state, pr_numbers?}`), `pr_links`, `pr_cache` (`{fetched_at, prs, error}`).

## Core Gaps

None blocked the smoke. `tests/github_bridge_plugin.rs` (listed in the inventory) no longer exists on the branch; C1 may add server-side coverage that loads this component.

## SDK Fixes

None.

## Tests

- `npm test`: 49 (37 existing pure tests; 12 new in `test/dispatch.test.ts`: the real `handle` over fake host functions — `gh_status`, import with PR skip and re-import, sync closing a done card's issue, standalone PR link, ungranted secret reported (tools and `gh_status`), denied `http_request` surfacing as the tool error, unknown tool cancelled, `card.step.after` closing / not closing / skipping without the secret, authed PR feed, 404).
- `peck-plugin check --repo`: ok. Runtime `load` example: `loaded`. `call` example: `mcp.tool.invoke` (`gh_status`), `card.step.after`, `http.request.authed` (`/prs`): ok.
- Smoke `scripts/plugin-smoke/github-bridge.json` (fixture `scripts/plugin-smoke/fixtures/github.mjs`, a GitHub REST stand-in on loopback with Bearer auth) against `.tooling/bin/peckboard-1ccd1d7b`: 17 steps green — project created, `project_id` set; `gh_status` (settings, secret, http); `gh_import_issues` (cards, store; PR skipped); card present; allowed GitHub call audited; `gh_link_pr` + its comment at the fixture; authed PRs & CI feed (user-authority) with the PR's checks and author; card moved to done → `card.step.after` PATCHes the issue closed at the fixture; operator drops `loopback` → `gh_sync_card`'s GitHub call DENIED by the network guard and audited; operator drops the secret → token read DENIED (audited as capability `settings`, `secret setting 'github_token' is not granted`) and reported by `gh_status`.

## Component

`dist/github-bridge.wasm`: 5,879,345 B (QuickJS).

## Lines Changed

`git diff --shortstat c14e3b5 HEAD -- . ':!package-lock.json'`: 16 files, +485 / −322.

## Not Done

- `build-plugin.yml` has not run on GitHub (the coordinator pushes `component-port`).
- No browser check: the plugin has no page (its feed renders in core's dashboard widget).

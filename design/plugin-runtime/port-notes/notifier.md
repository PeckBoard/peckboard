# Port Notes: `notifier`

Card A2b (pilot). Repository `.wt-plugin-runtime/peck-plugins/notifier`, branch `component-port`, base `abf25aa` (`PORT-BASES.md`). Version 0.1.0 → 1.0.0. TypeScript, QuickJS backend (default), no backend switch.

## Manifest

| Field                     | Value                                                                                            | Why                                                                                                                                                                                                                                                                                                                     |
| ------------------------- | ------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`            | `settings`, `secrets`, `http`, `cards`, `sessions-read`, `questions`, `projects`                 | Settings read; two secrets; brokered HTTP; the four hook capabilities (plan "Hook → capability")                                                                                                                                                                                                                        |
| `hooks`                   | `card.step.after`, `session.agent.ended`, `worker.blocked`, `project.paused`, `question.pending` | Unchanged                                                                                                                                                                                                                                                                                                               |
| `secrets`                 | `telegram_bot_token`, `discord_webhook_url`                                                      | Both were `secret: true` before                                                                                                                                                                                                                                                                                         |
| `network.hosts`           | `api.telegram.org`, `discord.com`, `discordapp.com`                                              | Telegram is a fixed host; Discord see below                                                                                                                                                                                                                                                                             |
| `network.origin_settings` | `ntfy_url`, `generic_webhook_url`                                                                | User-configured targets                                                                                                                                                                                                                                                                                                 |
| `network.lan`, `loopback` | `true`                                                                                           | The README promises self-hosted ntfy "over the LAN"; the old `http_request` allowed private and loopback targets. Hosts are still limited to the grants above, so LAN / loopback is reachable only through the two origin settings the admin sets (or a fixed host resolving there). An operator may grant without them |
| `concurrency`             | 1                                                                                                | Today's value                                                                                                                                                                                                                                                                                                           |

Settings: ids, types, defaults and help texts unchanged; `key` → `id`, `title` → `label`. `events` stays `string_list` and every `placeholder` stays: both needed an SDK fix (below).

## Deviations From the Plan and From Old Behaviour

- **Two origin settings, not three.** The plan counted `discord_webhook_url` as an origin setting, but the manifest rules refuse a secret origin setting (`origin setting '…' cannot be secret`: an origin is shown at consent, a secret is never shown). Keeping it secret (as the card requires) means Discord is reached through fixed hosts `discord.com` and `discordapp.com`. **Behaviour change**: a Discord webhook URL on any other host (a proxy, `ptb.discord.com`) is denied. Release note.
- **A denied setting read no longer fails the whole call.** If the operator does not grant `secrets`, reading a secret throws; the plugin now logs a warning and treats it as unset, so the other channels still deliver. Before, any `get_plugin_setting` failure failed the hook call.
- `console.error` → SDK `log("error", …)` (same Peckboard log, explicit level).
- Hook capabilities give more than the plugin uses: the TypeScript build imports every function of each requested interface (`cards`: `list-cards`, `create-card`, `update-card`; `questions`: `ask-user`, …), because ComponentizeJS imports the whole narrowed world. The plugin calls none of them. This follows from the plan's hook → capability rule, and consent shows it.

## State Audit

No module-level mutable state (`src/` has only `const` strings and pure functions). `concurrency` could be raised later without moving state; kept at 1 (today's value).

## SDK Fix Made in This Card

`peckboard-plugin-sdk/manifest` (committed on `feat/plugin-runtime`): setting kind `string_list` and optional `placeholder` added (`SETTING_KINDS`, `SettingDef`, `manifest.schema.json`, test in `settings_rules`). Without it `peck-plugin pack` refused the manifest. A `peck-plugin` from tag `plugin-sdk-v1.0.0-rc.1` still refuses it, so **CI for this plugin is red until the coordinator publishes the next SDK tag** and bumps `release.yml`, `package.json` and `package-lock.json` here. The TypeScript npm package did not change (no `--no-save` override needed); only the tool did.

## Tests

- `test/format.test.ts`: unchanged (18).
- `test/dispatch.test.ts`: new (13), through `setHostFunctionsForTesting`: one POST per configured channel with the old URLs, headers and bodies; all five hooks; unknown hook and no channel send nothing; `events` and `workers_only` filters; a failing channel does not stop the others; an ungranted secret reads as unset; manifest keeps the id, setting ids, hooks, secrets, origin settings and hosts; manifest version equals `package.json`.
- Server test `tests/notifier_plugin.rs` (Extism) is deleted by A5d and replaced by a smoke scenario (A7). It exercised real POSTs to a loopback mock; that path needs `loopback` granted.

## Not Done Here

- No `smoke.json`: the format arrives with A7's smoke harness; notifier has no MCP tool or route, so its scenario will deliver hooks and watch a loopback mock receive the POSTs.
- No end-to-end HTTP through the real host: the runtime's `call` example uses a stub host (settings unset, nothing sent).

## Lines Changed

Plugin commit `0663366` on `component-port` against base `abf25aa` (`git diff --numstat`): 16 files, +3034 / −518 in total; without `package-lock.json` 15 files, +500 / −288. Source under `src/`: +73 / −205 (`host.ts` 38, `index.d.ts` 19, `manifest.ts` 101 deleted; `index.ts` +11 / −21, `lib.ts` +7 / −7, `dispatch.ts` +55 / −19 of which most is prettier reflow). New: `manifest.json` 89, `test/dispatch.test.ts` 255, `.github/workflows/release.yml` 20. Deleted build files: `build.sh` 22, `esbuild.js` 17. `README.md` +51 / −34. Unchanged: `src/format.ts`, `test/format.test.ts`.

## B8: Narrowed Permissions (Version 1.0.1)

- **Narrowed.** `manifest.json` gains `"hooks_only": ["cards", "sessions-read", "questions", "projects"]`: the code calls only `get_plugin_setting` and `http_request` (`src/dispatch.ts`); the four capabilities are there for the payloads of the five hooks. Capabilities unchanged: `settings`, `secrets`, `http`, `cards`, `sessions-read`, `questions`, `projects` (four now hooks-only). Network unchanged (`lan` / `loopback` serve self-hosted ntfy and webhooks).
- **imports before** (1.0.0, rc.2-era build): `settings#get-plugin-setting, settings#set-plugin-setting, http#http-request, sessions-read#get-session, sessions-read#list-sessions, sessions-read#list-sessions-brief, sessions-read#session-events, sessions-read#read-session-events, sessions-read#list-all-sessions, questions#ask-user, questions#get-answer, questions#session-questions, questions#answer-question, cards#list-cards, cards#create-card, cards#update-card, projects#list-projects, projects#list-folders, scope#caller-scope, log#log` (20).
- **imports after** (1.0.1): `settings#get-plugin-setting, http#http-request, log#log` (3). `create-card`, `update-card`, `ask-user`, `answer-question`, `set-plugin-setting` and every `sessions-read` / `projects` function are gone (`peck-plugin inspect`: `hooks_only: sessions-read, questions, cards, projects`).
- **Component**: 5,730,038 → 1,663,203 B (the A10 build also drops the unused shims). `check` ok, `examples/load` → `loaded`.
- **Tests**: 32 (vitest; new: `hooks_only` list in the manifest test).
- **Smoke** (`scripts/plugin-smoke/notifier.json`, `peckboard-a652ed82`): ok, 14 PASS lines. New step `catalog: sessions-read, questions, cards, projects hooks_only, no function of them imported` (`GET /api/plugins` `declarations.hooks_only`); the `project.paused` hook (a `projects` payload) still delivers. The harness cannot call a hooks-only function: the component does not import any (see `imports:`), and no tool or route of the plugin reaches one, so there is nothing for the guard to refuse at run time; load refuses such an import and the guard refuses the call (runtime `tests/narrowing.rs`, A10). The smoke shows the narrowing through the catalog instead.
- **Build SDK.** Built from the published `plugin-sdk-v1.0.0-rc.3` tarball (the lockfile's, `rm -rf node_modules && npm ci`; the tarball holds the A10 build: `bin/host-functions.mjs`, per-function imports) with the branch `peck-plugin`; re-verified by the B8 parent from a clean install (2026-12-14). (An earlier draft said the rc.3 tarball lacked the A10 build; a fresh download of it contains `bin/host-functions.mjs`, and `peck-plugin-build` from it printed the per-function import list above.)

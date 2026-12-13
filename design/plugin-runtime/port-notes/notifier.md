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

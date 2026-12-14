# Port Notes: `pre-hatcher` (B3)

Base: `PeckBoard/pre-hatcher` `62f77f5` (0.5.1, Extism js-pdk). Port on `component-port` `e86f758`, version 1.0.0, backend QuickJS (default; the only Web API used is `crypto.randomUUID`, called inside `handle`).

## Manifest

| Field                                  | Value                                                                                             | Why                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| -------------------------------------- | ------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`                         | `store`                                                                                           | `store_put` / `store_get` / `store_delete` on the `pending` (by chat) and `by_temp` (by research session) collections (old `data_store`)                                                                                                                                                                                                                                                                                                                          |
|                                        | `sessions-read`                                                                                   | payload of `session.message.before` (message text, model, transcript); no `sessions-read` host function is called                                                                                                                                                                                                                                                                                                                                                 |
|                                        | `sessions-write`                                                                                  | taking the turn on `session.message.before` (cancel verdict), payload of `session.prehatch.answer` / `.cancel`; `create_session` + `session_meta_set` (research session), `dispatch_capture` (research turn), `deliver_message` (final message) (old `session_write`, `session_dispatch`)                                                                                                                                                                         |
|                                        | `sessions-control`                                                                                | `terminate_agent` on the research session after a code-driven delivery or a stale record (old `session_control`)                                                                                                                                                                                                                                                                                                                                                  |
|                                        | `questions`                                                                                       | `ask_user` for the opt-in, approval and clarifying cards (old `ask_user`). The `get_answer` wrapper in `src/host.ts` is unused (kept; same capability)                                                                                                                                                                                                                                                                                                            |
|                                        | `user-authority`                                                                                  | **kept**. The three session hooks are fired with `dispatch_scoped` (a user scope, no tool invocation). In `src/plugin/api/server_host.rs` `Caller::effective` / `trusted` grant that user scope to a plugin only when the grant has `UserAuthority`; without it `create_session` / `dispatch_capture` fail "no trusted caller context …" and `deliver_message` / `ask_user` / `terminate_agent` fail "no caller context …", so the plugin would never take a turn |
| `hooks`                                | `session.message.before`, `session.prehatch.answer`, `session.prehatch.cancel`, `mcp.tool.invoke` | unchanged                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `mcp_tools`                            | `pre_hatch_result`                                                                                | unchanged schema (old `provide_mcp_tools` is now the declaration)                                                                                                                                                                                                                                                                                                                                                                                                 |
| `concurrency`                          | 1                                                                                                 | today's value                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| settings, secrets, network, routes, ui | none                                                                                              | none used (the pre-hatch model and research prompt are core settings, resolved by core into the hook payload)                                                                                                                                                                                                                                                                                                                                                     |

Old manifest fields dropped deliberately: `repository` (no manifest field), `mcp_tools[].title` (`McpTool` has `name`, `description`, `input_schema` only).

Consent will show (from `peck-plugin inspect`): `store` (5 functions), `sessions-read` (6), `sessions-write` (6), `sessions-control` (5), `questions` (4), plus `scope` and `log`. The TypeScript build imports whole interfaces, so unused functions (`session_questions`, `answer_question`, `interrupt_session`, …) are imported too. Not predicted by the inventory: `questions` was listed there under the old `ask_user` permission only; `sessions-read` comes purely from the hook payload rule.

## Deviations From 0.5.1 (Release Notes)

- None in behaviour. Same hooks, tool, store collections (`pending`, `by_temp`) and stored record shapes; same question labels.
- Default call deadline is 15 s.
- A grant without `questions` makes every message pass through unchanged (the opt-in card cannot be raised, the hook returns `skip`); an idle research session is left behind, as in 0.5.1's headless fallback.

## State Audit

No module-level mutable state: `src/hatch.ts` holds only constants (collections, phases, labels, `STALE_MS`); all flow state is in the store. `concurrency` stays 1.

## Core Gaps

None. Every hook and capability path ran in the smoke.

## SDK Fixes

None.

## Tests

- `npm test`: 47 (32 existing `hatch.test.ts`; `ffi.test.ts` rewritten to check every called host function's capability is requested; 5 in `manifest.test.ts`; 9 in `component.test.ts`: the real `handle` over fake host functions — skip, malformed payloads, taking the turn, opt-in → research → enrich → approved delivery with `terminate_agent`, user cancel, tool refused to a non-research caller, unknown tool, `ask_user` DENIED → `skip` with nothing stored, `terminate_agent` outside the grant still delivers).
- `peck-plugin check --repo`: ok. Runtime `load` example: `loaded`. `call` example, one each (stub host): `session.message.before` → `skip` (stub `create_session` returns no id: the best-effort fallback), `session.prehatch.answer` → `cancel` "no pre-hatch pending", `session.prehatch.cancel` → `cancel` "nothing left to cancel", `mcp.tool.invoke` `pre_hatch_result` → `allow` with the "no pre-hatch pending" error.

## Smoke

`scripts/plugin-smoke/pre-hatcher.json` against `.tooling/bin/peckboard-1ccd1d7b`: 19 scenario steps green (three consecutive runs). Setup: mock provider on, `PUT /api/settings/pre-hatcher {"model":"mock:mcp"}`, chat session on `mock:happy-path` in the smoke folder. Then: tool listed; tool refused to the OAuth session; `POST /api/sessions/:id/message` → `pre-hatching` (session.message.before: sessions-read payload, create_session + session_meta_set, ask_user, store, user-authority scope); opt-in card redirected to the research session; placeholder carries `temp_session_id` and `mock:mcp`; research session is `expert_kind: pre-hatcher` on `mock:mcp`; answering "Yes, expand it" (`question-resolved`) fires session.prehatch.answer → `dispatch_capture`; the research prompt carries the message's ` ```mcp ` block, so the mock research session calls `pre_hatch_result` enrich (mcp.tool.invoke from the plugin-created session) and the approval card appears; approving delivers the enriched `user` event (`pre_hatch.enriched: true`) via `deliver_message`; `terminate_agent` audited as allowed `sessions-control`; a second message is cancelled via `POST /api/sessions/:id/prehatch-cancel` → `delivered_by: "plugin"` (session.prehatch.cancel); operator drops `questions`; the next message goes through unchanged; denial audited (`outcome: denied`, `capability: questions`).

Event reads are anchored on the `seq` of the preceding `question-resolved` (`?after_seq=`), because core's `ask_user` emits its `question` / `ask-user-requested` events on a spawned task that races the `pre-hatch` placeholder.

## Browser

No page.

## Component

`dist/pre-hatcher.wasm`: 5,826,036 B, sha256 `5cdeaf0b07fb6c3caecefd83e4cfb2a8c7c9a0f02129d408ae4d6f55807be0ac` (QuickJS, built from `e86f758`). With the SDK fix of `e83b6a50` (the QuickJS prelude no longer bundles the unused `URL` shim; see `port-notes/project-planner.md`, SDK Fixes): 1,779,721 B; smoke and tests green on both (B3 parent re-run).

## Lines Changed

`git diff --shortstat 62f77f5 e86f758 -- . ':!package-lock.json'`: 16 files, +602 / −221.

## Not Done

- `build-plugin.yml` has not run on GitHub (the coordinator pushes `component-port`).
- The clarifying-question path (`action: ask` → answer resumes the research agent with `skip`) is covered by unit tests only; the smoke covers opt-in, enrich/approve and cancel.

## B8: Narrowed Permissions (Version 1.0.1)

- **Narrowed.** `"hooks_only": ["sessions-read"]`: only the `session.message.before` payload needs it. `questions` stays a full capability (`ask_user` is called); the unused `get_answer` wrapper is no longer imported. Capabilities unchanged: `store`, `sessions-read` (now hooks-only), `sessions-write`, `sessions-control`, `questions`, `user-authority`.
- **imports before** (1.0.0): `store#store-put, store#store-get, store#store-list, store#store-delete, store#store-put-if-absent, sessions-read#get-session, sessions-read#list-sessions, sessions-read#list-sessions-brief, sessions-read#session-events, sessions-read#read-session-events, sessions-read#list-all-sessions, sessions-write#create-session, sessions-write#session-meta-set, sessions-write#set-session-system-prompt, sessions-write#dispatch-capture, sessions-write#resume-session, sessions-write#deliver-message, sessions-control#interrupt-session, sessions-control#terminate-agent, sessions-control#clear-session, sessions-control#set-session-model, sessions-control#send-message, questions#ask-user, questions#get-answer, questions#session-questions, questions#answer-question, scope#caller-scope, log#log` (28).
- **imports after** (1.0.1): `store#store-put, store#store-get, store#store-delete, sessions-write#create-session, sessions-write#session-meta-set, sessions-write#dispatch-capture, sessions-write#deliver-message, sessions-control#terminate-agent, questions#ask-user, log#log` (10). `answer-question`, `clear-session`, `send-message` and every `sessions-read` function are gone.
- **Component**: 5,826,036 → 1,756,816 B. `check` ok, `load` → `loaded`.
- **Tests**: 48 (new: `hooks_only` in `test/manifest.test.ts`).
- **Smoke**: ok, 26 PASS lines; new step `catalog: sessions-read hooks_only, no function of it imported`; `session.message.before` (the `sessions-read` payload) still takes the turn. Existing DENIED step (opt-in card without `questions`) unchanged. The harness cannot call a hooks-only function: the component does not import any (see `imports:`), and no tool or route of the plugin reaches one, so there is nothing for the guard to refuse at run time; load refuses such an import and the guard refuses the call (runtime `tests/narrowing.rs`, A10). The smoke shows the narrowing through the catalog instead.
- **Build SDK.** Built from the published `plugin-sdk-v1.0.0-rc.3` tarball (the lockfile's, `rm -rf node_modules && npm ci`; the tarball holds the A10 build: `bin/host-functions.mjs`, per-function imports) with the branch `peck-plugin`; re-verified by the B8 parent from a clean install (2026-12-14). (An earlier draft said the rc.3 tarball lacked the A10 build; a fresh download of it contains `bin/host-functions.mjs`, and `peck-plugin-build` from it printed the per-function import list above.)

# Port Notes: `experts` (B3)

Base: `PeckBoard/experts` `b614f1c` (0.2.3, Extism js-pdk). Port on `component-port` `662aa14`, version 1.0.0, backend QuickJS (default; `crypto.randomUUID` comes from the SDK, no other Web API used).

## Manifest

| Field                      | Value                                                                                                    | Why                                                                                                                                                                         |
| -------------------------- | -------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`             | `store`                                                                                                  | `store_put` / `store_get` / `store_list` on `pm_decisions`, `pm_grants`, `expert_briefs` (old `data_store`)                                                                 |
|                            | `sessions-read`                                                                                          | `list_sessions` — the plugin's own experts with their meta (old `session_read`). `get_session` was declared in 0.2.3 but never called; the wrapper is gone                  |
|                            | `sessions-write`                                                                                         | `create_session`, `session_meta_set`, `dispatch_capture` (no `clear_first`, so no `sessions-control`), `resume_session` (old `session_write`, `session_dispatch`)           |
|                            | `files-read`                                                                                             | `list_project_files` for `spin_up_experts` partitioning (old `project_files_read`)                                                                                          |
|                            | `questions`                                                                                              | payload capability of the `session.user.answer` hook; the code calls no `questions` function. The TypeScript build therefore imports the whole interface (consent shows it) |
|                            | `user-authority`                                                                                         | the four authed endpoints the page calls (old `user_authority`)                                                                                                             |
| `hooks`                    | `mcp.tool.invoke`, `http.request.before`, `http.request.authed`, `session.user.answer`                   | unchanged                                                                                                                                                                   |
| `mcp_tools`                | the 8 tools, schemas unchanged except `spin_up_experts.model` (see Deviations)                           | old `provide_mcp_tools`; the old per-tool `title` has no manifest field and was dropped (MCP clients show the tool name instead)                                            |
| `routes.public`            | `GET /plugin-api/v1/experts`                                                                             | the page                                                                                                                                                                    |
| `routes.authed`            | `GET list`, `GET pm/decisions`, `POST pm/answer`, `PUT pm/decisions/:id` under `/api/plugin-ui/experts/` | see Deviations                                                                                                                                                              |
| `ui.items`                 | `sidebar` item `experts` → `/plugin-api/v1/experts` with the lucide icon                                 | old `sidebar_items` (old `contribute_sidebar` is implied by declaring it)                                                                                                   |
| `ui.connect`, `ui.popups`  | none                                                                                                     | one self-contained HTML string, inline script and style, data through the parent fetch bridge                                                                               |
| `concurrency`              | 1                                                                                                        | today's value                                                                                                                                                               |
| settings, secrets, network | none                                                                                                     | none used                                                                                                                                                                   |
| `repository` (old field)   | dropped                                                                                                  | not in the manifest schema                                                                                                                                                  |

Inventory surprises: `get_session` is listed in the inventory but unused; `questions` was not in the old permission list (old core had no payload gate for `session.user.answer`).

## Deviations From 0.2.3 (Release Notes)

- **Authed endpoints moved** from `/api/plugin-ui/experts` and `/api/plugin-ui/pm/*` to `/api/plugin-ui/experts/list` and `/api/plugin-ui/experts/pm/*`. The web fetch bridge (`web/src/utils/pluginUiPath.ts`) forwards only `/api/plugin-ui/<plugin id>/…` (trailing slash), so 0.2.3's page got `path not allowed` for every call inside the app. Only the plugin's own page calls them.
- **Editing a decision from the page works.** The page sends `{title, decision}`; 0.2.3's `PUT` handler read only `{question, answer}` and always answered "answer is required". It now accepts both shapes (`decision`/`answer`, `title`/`question`; an empty title keeps the old one).
- **`spin_up_experts` takes an optional `model`** (`provider:model`, validated by core) for every expert session the call creates; omitted = the instance default, as before. Existing permanent experts keep their model. Added so the smoke (and users) can put experts on a specific model; the smoke uses `mock:mcp`.
- Default call deadline 15 s (core default).

Store collections (`pm_decisions`, `pm_grants`, `expert_briefs`), their record shapes, the per-session meta shape, plugin id and tool names are unchanged.

## State Audit

No module-level mutable state: every module holds only constants (`DEFAULT_MAX_EXPERTS`, `MAX_EXPERTS_CAP`, `PARTITION_WINDOW_BYTES`, `SUMMARY_LIST_CAP`, priming text, collection names, `MAX_BRIEF_CHARS`, `API`, the page HTML). All state is in the store and in core's `plugin_session_meta`. `crypto.randomUUID` / `Date.now` run only inside `handle`. `concurrency` stays 1. Note for a later raise: `pm_grants` is read-modify-write (`pmConsumeGrant` / `pmIssueGrant`) and would need `store_put_if_absent` or a lease before concurrency > 1.

## Core Gaps

None blocked the smoke.

For C1: `tests/experts_plugin.rs` exists on `main` but not on `feat/plugin-runtime`. If it comes back, it must load `peck-plugins/experts/dist/experts.wasm` (it loads `dist/plugin.wasm` through `PluginManager` with the Extism ABI, and skips when the file is absent) and call the authed endpoints under `/api/plugin-ui/experts/` (`list`, `pm/decisions`, `pm/answer`, `pm/decisions/:id`).

## SDK Fixes

None.

## Tests

- `npm test`: 33 (12 existing pure tests; 6 in `test/manifest.test.ts`; 15 in `test/component.test.ts`: the real `handle` over fake host functions — skip, malformed payloads, page served with inline assets and only its own API prefix, 404s, `spin_up_experts` (knowledge + question + PM, `model` passed through, permanent experts reused, priming), the list for page and agent, `ask_expert` consult and reply, briefs, the PM flow across tools and authed routes (record, notify, check, escalate gate, pending, answer + grant, supersede with grant), page edit with `{title, decision}`, `session.user.answer` feeding the question expert, a **denied** `list_sessions` returned as the tool's error while the answer hook still skips, a denied `store_list` as a 400, a function outside the manifest as "not available").
- `peck-plugin check --repo`: ok. Runtime `load` example: `loaded`. `call` example: `session.user.answer` (`{"fed":0}` and skip), `mcp.tool.invoke` (`pm_check_decisions`, `pm_record_decision` with a UUID id), `http.request.authed` `/api/plugin-ui/experts/list` (stub host).

## Smoke

`scripts/plugin-smoke/experts.json` against `.tooling/bin/peckboard-1ccd1d7b`: **16 scenario steps green** (plus harness setup: manifest, health, login, OAuth client, install, grant).

1. Page + core CSP (`http.request.before`). 2. Tools listed. 3. Mock provider on. 4. `src/main.rs` seeded (core `write_file`). 5. `spin_up_experts {max_experts: 1, model: "mock:mcp"}` (files-read, sessions-write) → one knowledge expert `src` plus question and PM experts. 6. Page list `/api/plugin-ui/experts/list` (sessions-read, user-authority). 7. The PM expert's session has model `mock:mcp`. 8. `ask_expert` to the knowledge expert with an mcp block (resume_session). 9. The plugin-created expert session ran `record_expert_brief` itself; `read_expert_brief` returns it (store). 10–11. `pm_record_decision` / `pm_check_decisions` for an explicit project. 12. Page PM board. 13. Page edit (`PUT …/pm/decisions/:id` with `{title, decision}`) supersedes. 14. Operator drops `sessions-read`. 15. `list_experts` **DENIED**. 16. Audit has `{outcome: denied, capability: sessions-read}`.

Not reachable in the harness (covered by the component tests and `call`): `questions` — `session.user.answer` fires only when a user answers a question from a **project worker** session; and the project-scoped PM escalation (`pm_escalate_to_user` needs a PM expert whose session is in the caller's project; the harness's OAuth session has no project).

## Browser

Sidebar page `/plugin-page/experts/experts` (headless Chromium, scratch server; seed: a `mock:mcp` chat session runs `spin_up_experts` on `mock:mcp`): the page lists "Global · Chat Sessions" with the knowledge expert `expert: src + web`, Question Expert and PM Expert with their badges; CSP header present on `/plugin-api/v1/experts`; 0 console messages, **0 CSP violations**; a probe `fetch("https://example.com/…")` is blocked by `connect-src 'self'`. Screenshot `design/plugin-runtime/screens/experts.png`. The PM board section is not in the screenshot: it shows only for PM experts inside a project (same harness limit as above).

## Component

`dist/experts.wasm`: 6,024,585 B on SDK rc.2 (what CI builds now), 1,995,646 B with the SDK fix of `e83b6a50` (the QuickJS prelude no longer bundles the unused `URL` shim; see `port-notes/project-planner.md`, SDK Fixes). QuickJS. Smoke and tests green on both (B3 parent re-run).

## Not Done

- `build-plugin.yml` has not run on GitHub (the coordinator pushes `component-port`).
- `session.user.answer` and the project-scoped PM escalation are not in the smoke (see Smoke).
- `DESIGN.md` (0.x migration design) left as is.

## Lines Changed

`git diff --shortstat b614f1c -- . ':!package-lock.json'`: 18 files, +1019 / −458.

## B8: Narrowed Permissions (Version 1.0.1)

- **Narrowed.** `"hooks_only": ["questions"]`: `questions` is only for the `session.user.answer` payload. `sessions-read` is not hooks-only (`list_sessions` is called), nor are `store`, `sessions-write`, `files-read`. Capabilities unchanged: `store`, `sessions-read`, `sessions-write`, `files-read`, `questions` (now hooks-only), `user-authority`.
- **imports before** (1.0.0): `store#store-put, store#store-get, store#store-list, store#store-delete, store#store-put-if-absent, files#list-project-files, files#read-file, files#read-file-base64, sessions-read#get-session, sessions-read#list-sessions, sessions-read#list-sessions-brief, sessions-read#session-events, sessions-read#read-session-events, sessions-read#list-all-sessions, sessions-write#create-session, sessions-write#session-meta-set, sessions-write#set-session-system-prompt, sessions-write#dispatch-capture, sessions-write#resume-session, sessions-write#deliver-message, questions#ask-user, questions#get-answer, questions#session-questions, questions#answer-question, scope#caller-scope, log#log` (26).
- **imports after** (1.0.1): `store#store-put, store#store-get, store#store-list, files#list-project-files, sessions-read#list-sessions, sessions-write#create-session, sessions-write#session-meta-set, sessions-write#dispatch-capture, sessions-write#resume-session, log#log` (10). `ask-user`, `answer-question` and the other `questions` functions are gone.
- **Component**: 6,024,585 → 1,968,066 B. `check` ok, `load` → `loaded`.
- **Tests**: 34. New: `hooks_only` in `test/manifest.test.ts`. `test/component.test.ts` "reports a host function outside the manifest as unavailable" now accepts the A10 SDK message (`… is not imported by this component`) as well as rc.2's `not available`.
- **Smoke**: ok, 23 PASS lines; new step `catalog: questions hooks_only, no function of it imported`. The existing DENIED step (`list_experts` without `sessions-read`) is unchanged. The harness cannot call a hooks-only function: the component does not import any (see `imports:`), and no tool or route of the plugin reaches one, so there is nothing for the guard to refuse at run time; load refuses such an import and the guard refuses the call (runtime `tests/narrowing.rs`, A10). The smoke shows the narrowing through the catalog instead.
- **Build SDK.** Built from the published `plugin-sdk-v1.0.0-rc.3` tarball (the lockfile's, `rm -rf node_modules && npm ci`; the tarball holds the A10 build: `bin/host-functions.mjs`, per-function imports) with the branch `peck-plugin`; re-verified by the B8 parent from a clean install (2026-12-14). (An earlier draft said the rc.3 tarball lacked the A10 build; a fresh download of it contains `bin/host-functions.mjs`, and `peck-plugin-build` from it printed the per-function import list above.)

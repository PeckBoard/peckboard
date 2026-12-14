# Peckboard — Claude Working Notes

Project layout, tooling commands, and the workflow Claude should follow
when changing this repo.

## Stack

- **Backend**: Rust 2024, Axum, SQLite via Diesel, single embedded binary.
- **Frontend**: React 19 + TypeScript + Vite + Zustand. Lives in `web/`.
  Built assets in `web/dist/` are embedded into the release binary at
  compile time via `rust-embed`.
- **Agents**: pluggable via the `AgentProvider` trait in
  `src/provider/agent.rs`. The ten first-party providers are trusted native
  crates (`peck-plugins/{antigravity,claude,codex,cursor,gemini,grok,kimi,mock,ollama,openai-compat}`):
  boot registers a native `CrateAgentProvider` (`src/plugin/crates.rs` +
  `src/provider/crate_provider.rs`) around the crate's hooks or around a
  signed native package of it; their host calls pass a per-provider allow
  table in `dispatch_crate_host`. There are no WebAssembly or third-party
  providers. Sessions pick a backend through the `provider:model` prefix on
  the model id — e.g. `claude:claude-opus-4-7`, `mock:happy-path`. Tests
  that only need a catalog entry may register `src/provider/test_double.rs`
  (`NoopProvider`); never at boot.
- **Plugins**: WebAssembly components (WIT world `peckboard:plugin`,
  `peckboard-plugin-sdk/wit/`) on an embedded Wasmtime, run by
  `peckboard-plugin-runtime/` behind `PluginManager`
  (`src/plugin/manager.rs`). A plugin gets only the capabilities its
  manifest requests and the operator granted (`plugin_grants`); every
  import passes the capability guard, denials are audited
  (`plugin_audit`). Host operations live in `src/plugin/api/`. Plugins live
  in their own repositories and are built with `peckboard-plugin-sdk/`
  (`peck-plugin` tool); only `session-control` is embedded
  (`peck-plugins-components/`). See `docs/architecture/plugins.md`.

## Commands

Run from the repo root unless noted.

| What                            | Command                                        |
| ------------------------------- | ---------------------------------------------- |
| Build (debug)                   | `cargo build`                                  |
| Build release (what CI ships)   | `cargo build --release`                        |
| Build web + local e2e binary    | `scripts/build-local-release.sh`               |
| Rust unit + integration tests   | `cargo test`                                   |
| Rust lint                       | `cargo clippy --all-targets --no-deps`         |
| Rust format                     | `cargo fmt` (or `--check` to verify)           |
| Web install                     | `cd web && npm install`                        |
| Web build                       | `cd web && npm run build`                      |
| Web lint                        | `cd web && npm run lint`                       |
| Web format                      | `cd web && npm run format` (or `format:check`) |
| Verify, proportional to changes | `scripts/verify.sh --changed`                  |
| Playwright e2e (sharded)        | `scripts/e2e-shards.sh 4`                      |
| Playwright e2e (single)         | `cd web && npm run e2e`                        |
| Playwright e2e (impacted)       | `scripts/e2e-impacted.sh`                      |
| Rebuild the e2e impact map      | `scripts/e2e-impact-map.sh`                    |
| Refresh provider model seeds    | `scripts/refresh-provider-model-seeds.sh`      |
| Playwright install (one-time)   | `cd web && npm run e2e:install`                |

First-party providers prefer live CLI/HTTP model discovery at runtime
(the crate's `refresh_models` hook). When discovery fails they serve a last-good catalog
cached in the plugin data store, then the compile-time `seed_models()`
fallback. After a provider ships new models, refresh checked-in seeds on a
machine with that CLI authenticated:

```bash
scripts/refresh-provider-model-seeds.sh           # probe + print drift
scripts/refresh-provider-model-seeds.sh --write   # rewrite seed_models()
scripts/refresh-provider-model-seeds.sh --check   # CI: non-zero on drift
```

The Playwright `webServer` block boots `target/verify/peckboard` with a
fresh `mktemp -d` data dir, so each run starts from a clean state.

### Local Builds vs the Shipped Binary

Every local e2e path (`verify.sh`, `e2e-shards.sh`, `e2e-impact-map.sh`,
a bare `npm run e2e`) builds through `scripts/build-local-release.sh`:

- **`--profile verify`** (`Cargo.toml`): release opt-level, but
  incremental, in its own `target/verify` dir, so a small Rust change or
  a web-only re-embed recompiles only what changed instead of
  re-optimising the whole crate. The separate dir stops it trading
  fingerprints with plain `cargo build --release` runs from other agents.
  The box's `~/.cargo/config.toml` disables incremental globally, so the
  helper passes `CARGO_INCREMENTAL=1`.
- **The web bundle is rebuilt only when an input is newer than
  `web/dist/index.html`** — vite rewrites every file in `web/dist`, and
  `build.rs` watches that dir, so an unconditional rebuild forced a Rust
  recompile even with no UI change.
- `PECKBOARD_E2E_BIN=../../target/release/peckboard` points the suite at
  a plain release build to test exactly what CI compiles.

**CI and shipped binaries are unchanged**: `Build Main` runs `npm run
build` + `cargo build --release` per target. CI runs **no tests** — it is
the compile gate only; the local suite is the only test gate. The verify
binary differs from CI's only in codegen units (256 incremental vs 16),
never in features or opt-level.

### Why the Suite Is Sharded

Specs mutate shared server state, so the suite runs `workers: 1` and
cannot share one server. Serialising ~480 tests costs ~14 minutes.
`scripts/e2e-shards.sh N` instead runs N Playwright processes side by
side, each `workers: 1` against its **own** server, port block, and data
dir — so every isolation assumption the specs already make still holds,
and a full run takes ~4 minutes. Playwright splits by spec file, so a
given spec runs in exactly one shard and fixed-path artifacts can't
collide.

### Running Only the Impacted Specs

`scripts/e2e-impacted.sh` runs just the specs a change can affect, using
`web/e2e/impact-map.json` (source file → spec files). e2e specs never
_import_ app source — they drive a browser — so that map cannot be
derived statically; it is recorded from a real run by
`scripts/e2e-impact-map.sh` (V8 coverage traced through the bundle
sourcemap for `web/src/**`, plus the server's route log joined to each
test's wall-clock window for `src/**`).

**This is the default for iterating; the merge gate is the full suite**
(see Definition of Done and Proportional Verify). Selection rules:

- Only build inputs count as changes (`src/**`, `web/src/**`,
  `web/e2e/**`, `migrations/**`, the build manifests) — scratch files,
  logs, docs, scripts, and dot-dirs can never force a run.
- A changed spec file selects exactly itself.
- Everything else goes through the map, and the selector falls back to
  the whole suite whenever it cannot prove a narrower set is safe — an
  unmapped source file, a shared primitive, a schema or build change, or
  no map on disk — and prints what it skipped and why.

Regenerate and commit the map after adding or substantially reworking
specs.

## Running the Binary While Iterating

**Always launch ad-hoc / scratch runs against a fresh tmp data dir
_and_ on a random high port, not the user's real install** — unless
the user explicitly asks you to use theirs:

```bash
PORT=$((20000 + RANDOM % 10000))
PECKBOARD_NO_RESUME=1 ./target/release/peckboard \
  --data-dir "$(mktemp -d)" \
  --port "$PORT" \
  --https-port "$((PORT + 1))"
```

The user's default data dir holds their real cards, sessions, and DB.
An in-development binary may write data the released version can't
read, or apply a migration that corrupts it. Default to a tmp dir
every time.

The user's real instance is usually already bound to the default
ports (`3344` / `3345`). Picking a random high port avoids
`Address already in use` failures _and_ ensures any traffic you
generate while testing can't accidentally reach the user's live
session. Pair the random port with the tmp dir — never one without
the other.

**Set `PECKBOARD_NO_RESUME=1` on every scratch run** — and always when
the data dir is a _copy_ of a real one. Otherwise boot starts agents on
its own — resumed sessions, running doc reviews, lost-background-task
wakes, the worker orchestrator, the repeating-task scheduler and login
keep-alive pings — in the real project folders and accounts those copied
rows point at. The flag turns all of them off (logged at info).

**Never blanket-kill `peckboard` processes.** The user may have their
own instance running alongside yours. If you need to stop a server
you started, track its PID — capture `$!` after backgrounding it, or
match on the `--data-dir` path you launched it with — and kill only
that one. Do not run `pkill peckboard` / `killall peckboard` /
`fuser -k <port>`; those will take down the user's session.

## Definition of Done

**After making code changes, run the verification cycle and fix anything
it surfaces before reporting done — use the script, do not run the steps
by hand:**

```bash
scripts/verify.sh --changed   # DEFAULT per change + small releases: only the checks the diff can break
scripts/verify.sh --impacted  # all Rust/web checks in full, e2e narrowed to what the change can reach
scripts/verify.sh --fast      # skip the release build + e2e (quick inner-loop check)
scripts/verify.sh             # the full suite — larger releases and nightly
```

The full run does, in order: `cargo fmt --check`, `cargo clippy
--all-targets --no-deps`, `cargo test`, the plugin-blob check, `cd web &&
npm run lint`, `npm run format:check`, then the local release build
(`scripts/build-local-release.sh`: web bundle incl. `tsc -b`, then the
binary Playwright boots) and the e2e suite via `scripts/e2e-shards.sh 4`.
Every step runs even if an earlier one fails, and it exits non-zero with
a per-step summary (with per-step timings) if anything failed.

### Proportional Verify

`scripts/verify.sh --changed [base]` classifies every changed build input
— commits since `base` (default `origin/main`), the working tree, and
untracked files; scratch, docs, and dot-dirs never count — via
`scripts/verify-changed.mjs`, and runs only what that change can break:

- **Nothing buildable** — nothing runs.
- **Web only** (`web/src`, `web/e2e/tests`, …) — eslint + prettier on
  the changed files, the web build (`tsc -b` + vite), the incremental
  binary re-embed, impacted e2e. No cargo fmt / clippy / test.
- **Rust** (`src/**`, `tests/**`, `peck-plugins/*/src`) — the web steps
  if web also changed, plus `cargo fmt --check`, clippy,
  `cargo test --lib`, and the integration tests that changed or whose
  file name matches a changed path segment (`src/service/tts/kokoro.rs`
  → `tests/*tts*`, `tests/*kokoro*`).
- **Schema / build / deps / shared harness** — `migrations/`, `src/db/`,
  `src/{main,lib}.rs`, `build.rs`, `Cargo.{toml,lock}`, `tests/common/`,
  plugin blobs, web build configs — escalates to the **full** suite.

A release's own version bump in `Cargo.toml` / `Cargo.lock` does not
escalate. The e2e step is `scripts/e2e-impacted.sh <base>`, which still
falls back to the whole suite whenever it can't prove a narrower set.

**Release policy.**

- **Small release** — one area, a handful of files, no escalation: one
  `scripts/verify.sh --changed` on the combined changes is enough.
- **Larger release** — several areas, a shared primitive, a new spec or
  flow, or anything you're unsure about: run the full `scripts/verify.sh`.
- **Nightly** — at least one full `scripts/verify.sh` a day, so anything
  the heuristics missed surfaces within a day.

CI compiles every shipped target on each push to `main` (the final build
gate) but runs no tests.

The impact map is recorded evidence, not proof — a stale one only narrows
wrongly, which is why the full suite stays in the rotation. Regenerate it
(`scripts/e2e-impact-map.sh`, one instrumented full e2e run, roughly 10–15
minutes) after adding or substantially reworking specs, and commit
`web/e2e/impact-map.json`.

### Subagents Run Targeted Tests Only

**Subagents (spawned child sessions working in parallel) never run the
full suite** — no `scripts/verify.sh` (not even `--changed`: it runs
clippy and every lib test), no full e2e run, no workspace-wide `cargo
test`. Parallel full runs are slow and fight over the machine's CPU and
memory. A subagent runs only the fast, targeted checks for what it
changed — the specific Rust test(s) or module (`cargo test --lib
<name>`), the specific e2e spec, and type-check / lint / format on the
files it touched — then reports back.

The main (parent) session runs `scripts/verify.sh` (`--changed` or full,
per the release policy above) **once per release**, on the combined
changes. When spawning a subagent, state this rule in its prompt.

### Faster Rust Tests: cargo-impact

`cargo impact` ([TRESTAP/cargo-impact](https://github.com/TRESTAP/cargo-impact),
config in `impact.toml`) runs only the Rust tests a change can affect. It
is what a **card, a subagent or an inner loop** runs instead of
`cargo test --lib` (1500+ tests, minutes of linking):

```bash
cargo impact list   # the tests that would run, and the reason for each
cargo impact run    # run them; when they pass, HEAD is recorded as tested
```

- It picks tests from three things: what git says is untested, a
  **coverage map** (`.impact/map.json`: which lines each test executed) and
  the **graphify code graph** (`graphify-out/graph.json`: which files
  depend on a changed file). When it cannot tell, it runs the whole
  package; a missing or old map never makes the selection smaller.
- Neither the map nor the graph is committed (both are in `.gitignore`).
  The map lives in the main checkout (`.impact/map.json`). In a worktree,
  where that file does not exist, name it:
  `CARGO_IMPACT_MAP=/home/infra/peckboard/.impact/map.json cargo impact run`.
- The map is built for a commit and needs a clean tree, which the main
  checkout rarely is (other sessions' uncommitted files). So it is built in
  a worktree of `main` kept at `.impact/wt` and copied into place:
  `cd .impact/wt && git checkout --detach origin/main && cargo impact map
update --jobs 8 && cp .impact/map.json ../map.json` (`map build` instead
  of `map update` to rebuild from nothing: one instrumented build and one
  process per test, slow and tens of GB, so check `df -h /` first; the
  worktree needs a copy of `web/dist`). `rustup` and the LLVM tools are in
  `~/.cargo/bin`, which is not on every shell's PATH.
- The root crate is the only package it sees. `impact.toml` maps the path
  crates (`peckboard-skill-format`, `peckboard-team-format`,
  `peckboard-skills-hub`, the provider plugins, the relay) to the root
  tests that exercise them. **The hub's own tests are not covered**: after
  a change under `peckboard-skills-hub/` also run
  `cargo test -j 8 --manifest-path peckboard-skills-hub/Cargo.toml`.
- It knows nothing about the web app: web changes still need eslint,
  `tsc -b` and the e2e specs (`scripts/e2e-impacted.sh`, or the one spec).
- It is **not** the release gate. The session that cuts a release still
  runs `scripts/verify.sh` (`--changed` or full) once on the combined
  change.

## Ship It: Commit, Push, and Release When Done

**When you finish a change and it passes verification, commit, push,
and cut a release — don't stop at a working tree and ask.** The user
expects every completed change to go out. The release flow:

1. Bump `version` in `Cargo.toml` (patch bump, e.g. `0.1.26` →
   `0.1.27`) and let `cargo build` refresh `Cargo.lock`. **If the
   release has user-visible changes, add an entry for the new version
   at the top of `web/src/whatsNew.json`** (`{version, date,
highlights}`): a few short highlights in plain words for someone who
   isn't a developer — what they can now do, not how it was built. The
   in-app "What's new" card shows it to users upgrading from an older
   version (`web/src/components/WhatsNew.tsx`).
2. Commit only the files you changed plus `Cargo.toml` / `Cargo.lock`
   (never `git add -A` — the tree holds many untracked scratch files),
   with a subject of the form `0.1.27: <short summary>` and a body
   describing the change.
3. `git push origin main` — `Build Main` builds the release binaries
   for that commit.
4. `git tag -a 0.1.27 -m "0.1.27: <short summary>"` then
   `git push origin 0.1.27` — the tag triggers `Publish Release`
   (`.github/workflows/release-promote.yml`), which attaches the
   binaries built for that commit.
5. Once the release is published, update `docs/downloads.md` (the
   Downloads page on peckboard.com) if it names anything that release
   changed — new or renamed binaries, platform notes, version examples.
   Commit + push to `main` (docs-only: no version bump, no tag).

**App releases (`mobile-X.Y.Z` tags) must always update
`docs/downloads.md`**: its app links are pinned per version (macOS DMG,
Windows exe/msi, Android APK + signing-cert fingerprint, the "Current
app release" line). Wait for the `Mobile Release` run to attach the
assets, check them with `gh release view mobile-X.Y.Z`, then repoint
every link and push.

If verification surfaces failures, fix them or confirm they are the
known pre-existing ones before shipping; say which in the commit body.

## Tests for New Features

Add tests **proportional to the change** — enough to lock in
behaviour, not enough to slow future refactors:

- **One** Rust unit/integration test per non-trivial backend module
  or behaviour (e.g. a new provider scenario, a new route's happy
  path). Reach for `Db::in_memory()` + the public API rather than
  mocking.
- **One** Playwright e2e test per new user-visible flow, using
  `mock:*` model ids so the test is deterministic and doesn't depend
  on the real `claude` CLI. Reuse the `authenticate` +
  `collectEventsUntil` helpers in `web/e2e/tests/mock-provider.spec.ts`.

Skip tests that only restate the implementation — every internal
helper, every error branch, every UI permutation. If a higher-level
test already covers it, leave it.

**Every feature change must be verified end-to-end with new e2e tests
before reporting done** — entry point, happy path, meaningful state
transitions, and any failure mode a user can actually trigger.
Unit/integration tests can pass while the feature is broken behind
the HTTP/WS/UI layers; e2e is how we confirm it works for a user.
That means one test per distinct user-visible behaviour, not one per
code branch. If the change is a pure backend refactor with no
user-visible surface, say so explicitly.

## Enforce Critical Invariants in the Type System

**When a function has a precondition that must be true for it to be
correct, make the precondition a parameter the caller can only obtain
by satisfying it.** Lint rules, code review, naming conventions, and
documentation all rely on humans noticing — the type system doesn't.
Use it whenever a "you must X before calling this" rule actually
matters for correctness.

The canonical example in this codebase is `SessionLock` in
`src/provider/manager.rs`. Per-session dispatch needs a mutex held
across the `is_running → spawn` decision, or two concurrent senders
both spawn agents. Earlier versions of the manager relied on every
caller remembering to `lock_session()` first — four code paths
forgot, and the resulting double-spawns took a long debugging session
to trace. The fix:

- `SessionLock` is a struct that owns the `OwnedMutexGuard<()>` AND
  carries the `session_id` it locked. It is `pub`, but its only
  constructors (`SessionManager::lock_session`, `try_lock_session`)
  acquire the mutex first.
- The dispatch method is `send_message_locked(&self, &SessionLock,
…)`. It uses `lock.session_id()` internally, so you can't pass a
  lock for "s1" and dispatch to "s2" by mistake.
- The old `pub send_message` is gone. Any future caller that tries
  to skip the lock fails to compile with `E0599: no method named
send_message`, not in code review.

**Reach for this pattern when** the invariant is load-bearing for
correctness (data race, security boundary, transaction scope, "this
must be true or we corrupt user data"), there's a small, well-defined
set of dispatch sites, and the proof token's constructor naturally
co-locates with the work that establishes the invariant. Concrete
forms:

- **Proof token**: a struct whose only constructors run the
  precondition check (the `SessionLock` shape).
- **Typestate**: distinct types for distinct states, with methods on
  each that move you to the next state (e.g. `Connection` →
  `AuthenticatedConnection`).
- **Borrowed witness**: take `&Foo` where the caller already holds a
  `Foo` that means "I did the check" — same idea as `SessionLock`
  but lighter-weight.

**Don't reach for this pattern when** the invariant is a soft
preference (style, performance hint, "usually X"), the constraint
spans a wildly heterogeneous set of call sites where forcing a
uniform shape adds more friction than it removes, or a simpler design
(making the dangerous method private, or just deleting the bypass
path) would work. Type-level enforcement has a real ergonomic cost
at call sites; spend that cost on the invariants that genuinely warrant it.

**When adding a new such invariant**, document the proof type next to
its definition with `// Proof token: bearer has done X. See
[caller] for an example.` so future readers know it's load-bearing
and not just bookkeeping.

## Component Reuse — Prefer Existing Components

**Before writing a new component, check whether one of the shared
primitives already does the job.** Repeatedly hand-rolling list rows,
dropdowns, headers, and context menus is how the app accumulates four
slightly different versions of the same widget that drift apart over
releases.

The frontend has a small set of shared primitives that every screen is
expected to use:

- **`Modal`** (`web/src/components/Modal.tsx`) — portal-rendered modal
  shell. Every dialog goes through this; don't render `.modal-backdrop`
  inline.
- **`List`** (`web/src/components/List.tsx`) — the list-of-things
  view (sessions / projects / repeating tasks / reports). Owns the row
  chrome, the 3-dot menu, right-click / long-press context menus,
  multi-select selection, and the floating bulk-action bar. New list
  views MUST use it.
- **`ListViewHeader`** (`web/src/components/ListViewHeader.tsx`) — the
  title + primary-action bar above a `List`. Use it for every top-level
  list page (Sessions, Projects, Repeating Tasks, Reports, Experts).
- **`Dropdown` + `MenuButton`** (`web/src/components/Dropdown.tsx`) —
  the only popup-menu primitive. Replaces every ad-hoc
  `list-view-dropdown` / `chat-toolbar-dropdown` / inline 3-dot menu.
  Supports dividers (`{ divider: true }`), danger items, submenus, and
  active markers. Don't roll a new menu shape — extend `MenuItem` if you
  truly need a new affordance.
- **`useContextMenu`** (`web/src/hooks/useContextMenu.tsx`) —
  right-click + long-press menu primitive. Shares the `MenuItem` shape
  with `Dropdown` so a row's right-click menu and its 3-dot menu can
  be built from the same list (`List` does this for you).
- **`ConfirmDialog`** (`web/src/components/ConfirmDialog.tsx`) — every
  destructive confirmation. Don't reach for `window.confirm`.
- **`FieldError`** (`web/src/components/FieldError.tsx`) — the inline
  validation message under a single input. Use it instead of appending to
  a form-wide banner: a banner that lists every constraint ends up naming
  fields the user filled in correctly. Pair it with a
  `.form-actions-reason` span stating why the primary action is disabled —
  a disabled button with no stated reason reads as broken.
- **`ExperimentalBadge`** (`web/src/components/ExperimentalBadge.tsx`) —
  the "Experimental" pill for a plugin whose registry entry or manifest has
  `stability: "experimental"`. Show it wherever the plugin is listed or
  headed; experimental plugins are never suggested in onboarding.
- **`FirstVisitHint`** (`web/src/components/FirstVisitHint.tsx`) — the
  one-time, dismissible hint at the top of a page a user opens for the first
  time (Projects, Views, Skills). Dismissal is per user in localStorage. Use
  it instead of a spotlight tour.
- **`SharedFileCard` + `FilePreviewModal`**
  (`web/src/components/SharedFileCard.tsx`) — a file an agent shared
  (`file-shared` event): icon, name, size, caption, inline thumbnail for
  images/videos, and an always-visible Download button; clicking opens the
  preview modal (image / video / highlighted text via `CodePreview`, else
  download-only). Bytes come from short-lived signed URLs
  (`POST /api/sessions/{id}/shared-files/{fid}/url`). Reuse it anywhere a
  downloadable agent artifact is shown.
- **`MockupPane`** (`web/src/components/MockupPane.tsx`, opened through
  `store/mockupPane.ts`) — the closable right-hand pane an agent's HTML
  mockup runs in. Fenced ` ```html ` blocks (via `chatMarkdownComponents`)
  and shared `.html` files open it. Mockups run in `GET /mockup-frame`
  (`src/routes/mockup_frame.rs`), never in a `srcdoc` frame: that inherits
  the app's `script-src 'self'` and its scripts silently don't run. Never
  add `allow-same-origin`: the opaque origin is what keeps a mockup away
  from the user's login.
- **`LinkPreviews` + `LinkPreview`** (`web/src/components/LinkPreview.tsx`)
  — previews for the http(s) links in a message (max 3, none from code):
  site cards, click-to-load sandboxed embeds (YouTube, X, Bluesky; at most
  four live frames app-wide, registered with `media/playback.ts`), inline
  media, and live cards for links to this instance (session / project /
  card / view / report, loaded with the viewer's own permissions). Data via
  `store/linkPreviews.ts` (deduped, negative-cached
  `GET /api/link-preview`). Drop `<LinkPreviews text={…} />` under any
  message body that can carry links.

- **`ProviderSetupPanel`** (`web/src/components/ProviderSetupPanel.tsx`,
  state in `store/providerSetup.ts`) — takes a CLI provider from nothing to
  usable: install (`/api/provider-setup`, a fixed server-side command table,
  never a client-supplied command), sign in, turn on. Used by the setup wizard
  and Settings → Providers. It needs no working agent, which is why the wizard
  must not fall back to `startInstallSession`.
- **`HostSignInModal`** (`web/src/components/HostSignInModal.tsx`) — shared
  host CLI sign-in used by ProviderSetupPanel in Settings and onboarding.
  Uses fixed provider setup login routes; Cursor opens an authorization link,
  Gemini also accepts Google's returned code. Reuse it for host logins rather
  than creating an account store.
- **`HelpTip`** (`web/src/components/HelpTip.tsx`) — the (?) "What's
  this?" button next to a label or heading whose word a new user may not
  know: `<HelpTip term="project" />`. Text comes from the shared
  `HELP_TERMS` glossary in `web/src/utils/helpTerms.ts` (session, folder, project, card, workflow, worker,
  model, effort, systemPrompt), each with a "Learn more" link under
  `DOCS_BASE`. Add a term there rather than writing one-off copy, so a word
  reads the same everywhere it is explained.
- **`EmptyState`** (`web/src/components/EmptyState.tsx`) — what a page
  shows when it has nothing: a title, one plain sentence on what the page is
  for, the main action, and a `HelpTip` (`term`) and/or "Learn more" link
  (`docs`). Pass it to `List`'s `emptyState` slot; don't hand-roll
  `.list-view-empty` markup for a top-level page. Filter-no-match, loading
  and error states stay one-liners.
- **`PluginConsentDialog` + `usePluginConsentStore`**
  (`web/src/components/PluginConsentDialog.tsx`, `store/pluginConsent.ts`)
  — the one consent dialog for component plugins, mounted once in `App.tsx`
  (admins). Any screen asks for it with `usePluginConsentStore.getState().open(id)`
  (registry install, a legacy plugin's Update, Settings → Plugins "Review
  access"); without a request it prompts for the first `pending` /
  `update_pending` plugin. Never render a second approval prompt.
- **`CapabilityList`** (`web/src/components/CapabilityList.tsx`) — a
  read-only list of capability ids in plain words, from the shared
  `CAPABILITY_TEXT` table in `web/src/utils/pluginCapabilities.ts`. Add a new
  capability's words there, not in a component.

**Naming and ordering of menu items must match across surfaces.** If a
session's chat-toolbar 3-dot menu says "Clear session", the tab
right-click menu and the sessions-list row menu must say the same.
"Clear session" / "Terminate agent" / "Delete" / etc. — same label,
same order, everywhere. The current canonical session menu order is:

```
Rename
─────────
Model >       (submenu, current value as hint)
Effort >      (submenu, current value as hint)
─────────
Clear session
Terminate agent
Delete        (danger)
```

The TabBar tab context menu adds "Close tab" above (it's a tab
property, not a session property), but the rest matches.

**Don't invent new dropdown shapes.** The model picker, effort picker,
workflow picker, and 3-dot overflow menu are all the same primitive
with different items. Replace any new variant with `MenuButton` / a
`MenuItem[]` list.

**Don't invent new card or row chrome.** `.list-view-row` and its
descendants are the shared row skin. If you need a new column on a row,
add it inside the `renderItem` slot, not as a new component.

**When you DO need something new**, add it next to the existing shared
primitives (`web/src/components/`) and document it here. A "shared
primitive" is a component used by ≥ 2 different views; until then, leave
it where it lives.

## Migrations — READ THIS BEFORE ADDING ONE

**Peckboard runs on real user data. Data loss is not acceptable. A
migration that drops a column, drops a table, alters types, or runs
incorrectly on existing DBs is a P0 incident.** Migrations have
already silently corrupted live databases once on this project.

### Think Hard Before Adding One — but Use Real Schema When You Do

**Migrations are unavoidable; treat the decision to add one as
weighty, not the way you express it.** Don't dodge a migration by
stuffing typed data into a JSON blob — you lose every
schema-on-write protection (types, NOT NULL, FKs, UNIQUE, indexes)
the moment data goes into a `TEXT` column, and bugs that schema
would have caught at write time turn into silent corruption.

Before reaching for ALTER / CREATE, ask:

- **Is this state actually durable?** Per-browser prefs (theme,
  layout) and per-session ephemera belong in localStorage /
  sessionStorage / a Zustand store, not the DB.
- **Can it be derived at query time?** Aggregations and "summary"
  fields are often cheaper to compute than to store and keep in sync.
- **Is the data shape really this volatile?** If one feature needs
  five migrations, the schema is wrong — redesign so the columns
  generalise (e.g. an event log with `kind` + typed payload tables,
  instead of bolting a new flag onto a wide row each release).

Once it's real, durable, structured state, **add a proper column or
table.** Use the right type. Add the constraint. Add the index. JSON
is only appropriate for genuinely free-form data the application
never queries against (e.g. opaque provider-event payloads in
`events.data`).

### When You Must Add One

Treat it like a one-way door — every shipped migration runs forever
on old DBs and can never be deleted. So:

- Make the change as small as possible. Don't bundle unrelated columns.
- **Never DROP** in a forward migration without an explicit
  conversation about acceptable data loss. Leave the obsolete column
  unused; remove it (if ever) much later.
- **Never change a column's type** in-place. Add a new column,
  backfill, switch reads, leave the old column.
- Backfill rows in the same migration when the new column is
  `NOT NULL` — otherwise existing rows blow up at write time.
- Provide a working `down.sql`. You will need it locally even if you
  never run it in production.

### Hard Rules

1. **Version numbers MUST be globally unique.** Diesel keys applied
   migrations by the numeric prefix (`00000000000003` in
   `00000000000003_user_tabs`). Two directories with the same prefix
   make diesel mark one applied and silently skip the other.
   `build.rs` rejects duplicates, but you still need to pick a fresh
   number — pull `origin/main` first, or use a Unix timestamp prefix
   (`date +%s`) on parallel branches.

2. **`CREATE TABLE` / `CREATE INDEX` must include `IF NOT EXISTS`.**
   Cheap insurance against a duplicate-version migration getting
   re-run on a DB that already has the object.

3. **`ALTER TABLE … ADD COLUMN` cannot be made idempotent in SQLite.**
   If you add a column, also add a defensive check in
   `src/db/repair.rs::ensure_schema()` that adds it on startup if
   missing — the only way to heal DBs from older versions when a
   migration has gone wrong.

4. **Never edit a migration after it has been merged.** Add a new
   one. Diesel decides whether to run by version, not by content;
   editing an applied migration produces silent schema drift between
   fresh and existing DBs.

5. **Test with a non-empty DEV DB — never the user's live DB or a
   copy of it.** Build the dev DB from the _previous_ release: boot the
   last released binary on a `mktemp -d` data dir with
   `PECKBOARD_NO_RESUME=1`, seed realistic rows through the HTTP API
   (folders, projects, cards, sessions with mock-provider events, queued
   messages, env vars), stop it, then boot the new binary on the same
   dir and compare row counts. Most migration breakage only surfaces
   when the table already has rows. The live DB holds the user's real
   data and plaintext provider credentials, and the agent sandbox denies
   agents access to it anyway.

### Required Workflow When Adding a Migration

```bash
mkdir migrations/$(date +%s)_what_this_does
# write up.sql + down.sql (both with IF NOT EXISTS where supported)
cargo build                       # build.rs rejects duplicate versions
cargo test --lib                  # in-memory migrations + schema tests
# then: previous-release binary seeds a dev DB in mktemp -d, new binary
# migrates it (both with PECKBOARD_NO_RESUME=1); counts must match
```

If `cargo build` fails with "duplicate migration version", rename the
new migration. Don't suppress the check.

### Backfilling a Botched Migration

If you discover a column / table that should exist but doesn't on some
DBs, **do not** rely on a new migration to add it (it'll fail on DBs
that already have the column). Add the check to
`src/db/repair.rs::ensure_schema()`; that runs after diesel migrations
and is required to be idempotent.

## Conventions

- Model ids carry a provider prefix (`claude:`, `mock:`). Bare model
  strings default to `claude:` for backward compat with stored
  sessions/cards.
- Use the shared `crate::provider::agent::emit_event` helper from the
  host when a provider-emitted event is persisted.
- First-party providers are trusted native crates under
  `peck-plugins/<id>/`, wired into boot via `CrateHooks` in
  `src/plugin/crates.rs`. A new host call a provider needs goes into its
  allow table in `src/provider/crate_provider.rs`. Do not hand-roll an
  `AgentProvider` in `src/provider/` — implement it in a provider crate.
- A new plugin capability, hook or import starts in
  `peckboard-plugin-sdk/` (WIT, manifest crate: `hooks.rs`,
  `capability.rs`, `imports.rs`), then the runtime's guard, then
  `ServerHost` in `src/plugin/api/server_host.rs`, and its consent words in
  `CAPABILITY_TEXT` (`web/src/utils/pluginCapabilities.ts`). No host
  operation may dispatch a hook into plugins synchronously (see
  `server_host.rs`).
- **Markdown headings use Title Case** (AP-leaning). Capitalize
  principal words; always capitalize the first and last word. Keep
  articles, coordinating conjunctions, and short prepositions
  lowercase mid-title (`a`, `an`, `the`, `and`, `but`, `or`, `for`,
  `of`, `to`, `in`, `on`, `at`, `by`, `with`, `from`, etc.). Preserve
  identifier-shaped tokens verbatim: inline code, ALL-CAPS emphasis
  (`READ THIS BEFORE ADDING ONE`), acronyms (`HTTP`, `MCP`),
  mixed-case names (`ESLint`, `GitHub`), and digit+letter tokens
  (`e2e`, `OAuth2`).

## Memory and Teams

- **Memory** has two kinds. Long-term notes belong to a folder
  (`folder_memories`, `src/db/crud/folder_memories.rs`), short-term notes to
  a session (`session_memories.expires_at`). The "Memory" prompt section
  (rules + notes) is rendered in `db::crud::render_memory_prompt` and
  appended for every provider in `provider::manager`. Change the rules text
  there, not per provider.
- **Teams** are sets of PeckBoard servers with no accounts
  (`src/service/teams.rs`, `src/routes/teams.rs`, Settings → Marketplace →
  Teams). A team is a signed membership log; the format and the role rules live in the
  `peckboard-team-format` crate, shared with the hub
  (`peckboard-skills-hub/src/teams.rs`, contract in its `API.md`). **Change
  a rule in that crate only**, never on one side: the hub and every member
  server must judge a record identically, or a record one accepts breaks
  the team for the other.
- The server never trusts the hub about membership: every fetched log is
  replayed and must continue the pinned `teams.log_len` / `log_head`. Keep
  that check on any new read path.
- **Public listing** (Settings → Marketplace → Teams, `PublicListing.tsx`; `get_listing` /
  `set_listing` in `service::teams`, `GET`/`PUT /api/teams/{id}/listing`):
  only an owner lists a team, changes its public name and description, or
  unlists it. The listing is a separately signed `Listing` document, never a
  log record; the server signs it with `sign_team_listing` (its own context)
  and judges it only with `Listing::check_new` / `in_effect` over its own
  verified log, never by the hub's `public` flag alone. Join requests from
  the public page (`?include=public`, `source: "public"`) have no invite or
  proof: the UI marks them, shows the locally computed
  `public_request_code`, and approval adds a plain member. The asking side
  learns of them through `GET /api/teams/my-requests`, only when the
  install is registered with the websites (`web_login::local_identity`),
  and turns each one into a pending team without an invite, so the normal
  approve → fetch log → verify path joins it.
- The hub serves `skills.peckboard.com`, `team.peckboard.com` and
  `memory.peckboard.com` from one program on skills-01. Deploy the hub
  **before** releasing a core version that calls a new hub endpoint.
- Tests: `tests/teams_hub.rs` runs three servers against the real hub
  in-process (the hub is a dev-dependency; the public-page request goes
  through the same hub's web routes); `web/e2e/tests/teams.spec.ts`
  runs against a real hub binary that `scripts/build-local-release.sh`
  builds and `web/e2e/playwright.config.ts` starts
  (`PECKBOARD_TEAM_HUB_URL`), with the spec playing the other server.

## Assistants

- There can be several **named voice assistants** (`assistants` table,
  `src/db/crud/assistants.rs`, `/api/assistants`). Each row owns one voice
  session (`sessions.expert_kind = 'voice'`); topics, memory and the relay
  queue hang off that session id. Exactly one row is the default: who
  answers when no name is said, and who owns a scheduled task that names no
  assistant.
- **Never look for "the voice session".** Code that needs one holds an
  `AssistantRef` (`src/service/assistants.rs`), obtainable only by resolving
  an assistant id or the default. The old oldest-voice-session lookup was
  deleted on purpose. The `/api/voice/*` routes take `?assistant=<id>`.
- An assistant's prompt is the shared voice prompt plus its identity (name,
  job, the other assistants): `voice_prompt::assistant_prompt`. An install
  with only the unnamed default Assistant gets the shared prompt unchanged.
  Call `apply_to_voice_session` after anything that changes the roster.
- Assistant-target repeating tasks carry `repeating_tasks.assistant_id`
  (`NULL` or a deleted assistant = the default one).
- `assistant_handoff` (voice-only MCP tool) queues a task for another
  assistant through the relay gate; the receiver reports to the user in its
  own conversation.
- Web: the voice store (`web/src/store/voice.ts`) talks to one assistant at
  a time (`assistantId`, `switchAssistant`); `withAssistant`
  (`web/src/voice/activeAssistant.ts`) adds `?assistant=` to voice-route
  calls. Call by name is `addressedAssistant`
  (`web/src/voice/assistantName.ts`), matched on the transcript in the
  browser. Room mode (others take the floor when they start answering;
  "everyone, …" asks each in turn) is client-side in the same store.
- **Assistant presets** (the "Start from" gallery) are items of the skills
  system with `Kind::Assistant` (`peckboard-skill-format`), not a separate
  feature: same `skills` table (`kind` column), sources, versions, publish
  and content guard, so they have the same scopes — private, team (a team
  skill source) and public (the hub). The wrapper is
  `src/service/skills/presets.rs`; routes are `/api/assistant-presets*` in
  `src/routes/assistants.rs`. Rules that keep the two kinds apart:
  - `Db::list_skills` / `get_skill` and the `service::skills` functions
    take a **required** `Kind`. Never add a lookup without one: that is
    what stops a preset being attached to a session as a skill.
  - A preset is filed under `assistants/<slug>/<version>/ASSISTANT.md` (team
    repo and hub `/assistants/index.json`), never under `skills/`, so an
    install that predates presets cannot list one as a skill.
  - The body of a preset document is a `PresetBody` (title, suggested name,
    colour, job). `validate_preset` runs wherever one is stored or fetched;
    change the rules in the format crate only (the hub runs the same check).
  - Using a preset **copies** its job into the new assistant. Do not add a
    live link: a changed public preset must never rewrite the instructions
    of a running assistant.
  - The five built-ins stay in `service::assistants::TEMPLATES`.
- **Assistant bundles** (`src/service/skills/bundles.rs`): a preset whose
  `requires:` lines bring skills and memory. Publishing goes skills →
  memory → preset **last**, after the content check on everything that
  leaves the server, so a stopped publish never leaves a preset pointing at
  a missing part. A part's source is its scope (`hub`, `team:<id>`,
  `local`); a team part goes only to the source linked to that team
  (`skill_sources.team_id`, one source per team), never to the hub.
  Membership is this server's own team list. Installing makes a **new**
  assistant and records `assistants.origin_*`; every install path (Start
  from, website request, website action) goes through `bundles::install`.
- **Origin and updates** (`src/service/skills/versions.rs`; tables
  `assistant_snapshots*`, `assistant_publications`): an installed assistant
  remembers its preset (`assistants.origin_*`) so a newer version can be
  offered. The poller only **looks** for newer versions; an update runs only
  when an admin asks (Versions tab, update dialog, or a website `update`
  confirmed in Requests), **never automatically**. An update is three-way
  (installed as / now / new version): a job the user edited is kept unless
  they choose otherwise, notes are never removed, and a backup (last 5) is
  taken first; the Versions tab switches between backups. Delete asks what
  else goes (`DeleteOptions`: the skills it brought, its memory kept as a
  private memory item, its published versions).
- **Memory items** (`Kind::Memory`, `src/service/skills/memory_items.rs`,
  `/api/memory-items*`): the notes an assistant starts with, shared like
  skills (private / team / public), filed at
  `memory/<name>/<version>/MEMORY.md`. Export screens every note
  (`guard::check_notes`) and proposes flagged ones unticked; the folder's
  long-term notes are never exported. Only an item made on this server is
  shared onward, and the screen runs again for every target. Install
  **copies** the notes into the assistant's own notes
  (`session_memories.origin = memory:<name>@<version>`, never expire);
  nothing links them afterwards.

## Hub Websites

- The hub (`peckboard-skills-hub`) serves web pages on skills.,
  assistant., team. and memory.peckboard.com (`src/web.rs`, `src/web/*.rs`,
  the A1 theme in `src/web/site.css`): server-rendered HTML that works
  without its one script, strict CSP. Everything shown there is
  attacker-controlled (names, descriptions, bodies, handles): every
  interpolated value goes through `esc()`.
- There are no accounts. **Sign-in is approved from the user's own
  PeckBoard**: the site shows a code, an admin types it in Settings →
  Marketplace → Requests (`web/src/components/marketplace/MarketplaceRequests.tsx`,
  `src/service/skills/web_login.rs`, routes `/api/hub-web/*`, admin only),
  and the server tells the hub with a request signed by the install key.
  A server registers with the hub (`POST /api/register`) **on first use
  only**, never at boot or on a timer (owner decision, 2026-11-30).
- Rules agreed with Infra; do not loosen them without asking:
  - Cookies are host-only `__Host-` cookies (Secure, HttpOnly,
    SameSite=Lax, Path=/). **Never a `Domain=.peckboard.com` cookie**:
    other things live under that domain that the hub does not run.
  - Never read `X-Forwarded-Proto` / `X-Forwarded-For` for a decision (the
    proxy forwards client-supplied values).
  - The hub does **not** send HSTS; the load balancer does.
  - `PECKBOARD_HUB_HOSTS` is the allow-list of hostnames; pages on any
    other host get 421. The other machine routes answer on any host, but
    `/api/live` applies the same allow-list (its handshake signature is
    bound to the hostname).
  - Every state-changing browser request checks `Origin` against that
    list (SameSite does not protect against sibling subdomains).
  - Signing in on one site carries to another through the handoff
    (`/web/handoff*`): the one-time code travels only in a POST body, is
    bound to the target host and to a state cookie of the browser that
    asked, and the Continue page sends `Referrer-Policy: strict-origin`.
  - **One first-party script**, `static/live.js`, served as
    `/static/live.<hash>.js` (first 16 hex of its SHA-256,
    `src/web/live.rs`). The CSP pins `script-src` to that exact URL (never
    `'self'`), with `require-trusted-types-for 'script'`,
    `trusted-types 'none'`, `base-uri 'none'`, `form-action` self + the
    handoff targets, and `wss://<host>` in `connect-src`. The script never
    writes HTML (only `textContent`, attributes, classes). Every response
    that can carry user text (`/s/*`, `SKILL.md` / `ASSISTANT.md` /
    `MEMORY.md`, `/index.json`, `/api/*`, error pages) has a non-JS
    `Content-Type` and `X-Content-Type-Options: nosniff`.
  - **WebSockets** (`src/live.rs`, `src/web/live.rs`; limits in
    `peckboard_skill_format::live`). `/web/live` is push-only to the
    browser: exact `Origin` at upgrade, login cookie required, no query
    string; every action stays on an Origin-checked POST
    (`POST /web/actions`). `/api/live` is a server's channel: its handshake
    is signed over host + path + time (±60 s) + nonce (replay cache), one
    socket per server identity (a new one replaces the old), frames routed
    only by the verified identity, failed handshakes rate-limited per
    address. Both ping every 25 s and close after two missed pongs; async
    tasks with small queues and frame caps; caps per session / login, per
    address (`X-Real-IP`, set by the proxy) and a global 2000. **No token in
    any WS URL or query string** (the proxy logs request lines).
- **Trusted website session** (owner + Infra, 2026-12-01). At sign-in the
  browser makes a non-extractable WebCrypto key pair; its public key is
  shown and approved in PeckBoard together with the code
  (`website_approvals`). Every action is signed by that key in the browser
  and verified by PeckBoard, so the hub can relay an action but never mint
  one. The window is bound to that browser session + host, sliding 8 h with
  a 12 h hard cap (`actions::trusted_until`); "End all website sessions"
  takes effect at once; every website action shows a notification.
  **Which actions run directly is the one `CLASSIFICATION` table in
  `peckboard-skill-format/src/actions.rs`** (mirrored in `API.md`): direct =
  `rename_assistant`, `approve_join` (as `member` only: as `admin` it is
  confirm, the one parameter rule, in `WebAction::class`), `decline_join`,
  `invite`, `edit_listing`; everything else (install, update, on/off,
  assistant job, remove skill, delete assistant, remove member, leave team,
  publish, unpublish, transfer) waits for an admin in Settings → Marketplace →
  Requests, which shows the full text it would write. Change the table
  there only; never decide a class by matching kind names elsewhere, and
  judge a concrete action with `WebAction::class`, not `kind().class()`.
- **Install requests** (Install on a hub site → the hub queues it):
  `src/service/skills/install_requests.rs`, routes
  `/api/hub-web/install-requests*` (admin only), shown in Settings →
  Marketplace → Requests (`web/src/components/marketplace/MarketplaceRequests.tsx`). A request
  decides only kind + name (validated); the text and version come from this
  server's own public source, never from the request. Only a registered
  server (`web_login::local_identity`) asks: the collab poller and the
  Requests page check; the last pending list sits in `core.skills-hub` →
  `install_requests` ("seen before" for the push + the
  `hub-web-install-requests` WS event, and the Settings badge via
  `?cached=true`). Nothing installs without an admin pressing Install.
- **Website actions and the live channel** (`src/service/website/`,
  routes `src/routes/website.rs`): `gate::handle` is the only way a
  website action runs. It checks this server's own approval record
  (`website_approvals`), the browser key's signature, replay and the
  trusted window, takes the class from `actions::CLASSIFICATION`, audits
  every action (`website_actions`) and holds the rest for an admin.
  `exec::run` is private: a direct run needs a `TrustedWebSession`, a held
  one an `AdminConfirmation`. Never trust a hub frame's classification, and
  never take text, a version or a source from it. `live` connects only for
  a registered server and is off under `PECKBOARD_NO_RESUME`; the signed
  GET polls stay as the fallback.

## Database Upkeep

- Settings → Data → Database (`web/src/components/DatabaseMaintenanceSection.tsx`,
  routes `/api/settings/database/*`, admin only) is backed by
  `src/service/db_maintenance.rs`: size readout, cleanup, compact
  (`VACUUM`), integrity check.
- The cleanup is a fixed list of `Rule`s (one table + one SQL condition).
  Preview and delete are built from the same pair, so they cannot disagree.
  **A new table with no foreign key onto its parent needs a rule there** —
  and, better, a delete in the parent's delete path. Never add a rule for
  `usage_events`, `card_sessions` or `pending_actions`: they outlive their
  parents on purpose.
- Rules marked `hourly` (expired logins and tokens, old website activity
  and sign-ins) also run from the retention sweeper, followed by
  `PRAGMA optimize`.
- The integrity check and the table counts go through `Db::read` (see
  below), so they do not hold the write connection. `VACUUM` stays on
  `with_conn`.
- An index added by a migration also goes into `LOOKUP_INDEXES` in
  `src/db/repair.rs`, with a case in the `the_planner_uses_the_lookup_indexes`
  test that proves SQLite picks it for the query it was added for.
- **Speed is fixed on SQLite, not by moving to Postgres** (owner decision,
  2026-11-27). The whole server shares one connection behind a mutex, so one
  slow call stalls every other. `src/db/slow_ops.rs` tallies, per call site
  of `Db::with_conn` / `with_conn_blocking` (`#[track_caller]`), every call
  whose wait plus run time reaches 100 ms; Settings → Data → Database lists
  the worst (`GET /api/settings/database/slow`). Keep `with_conn` a plain
  `fn` returning a future: as an `async fn` it loses the call site.
- The file database runs `synchronous=NORMAL` (set in `Db::open`): an app
  crash loses nothing, a power loss can lose the last seconds of commits,
  never the file. Do not switch it back to `FULL` without asking.
- **Reads go through `Db::read` / `Db::read_blocking`, writes through
  `Db::with_conn` / `with_conn_blocking`.** `read` runs on a small pool of
  read-only connections (WAL), so it never waits for a write and never
  makes one wait; it sees every write that already returned. The pooled
  connections are `query_only`: a closure that inserts, updates or deletes
  through `read` fails at runtime **on a file database only** — an
  in-memory test database has one connection and `read` falls back to it,
  so unit tests will not catch the mistake. Only move a function to `read`
  after checking its closure is nothing but SELECTs, and keep
  read-then-write sequences that must be atomic inside one `with_conn`.

## Usage Limits and Recovery

- **A usage-limit notice is a limit stop, not a completed turn.** A CLI
  out of quota answers with one line ("You've hit your weekly limit ·
  resets 8am (UTC)") and a clean result. `PluginProviderRuntime::stamp_limit_stop`
  (`src/provider/plugin_provider.rs`) stamps that `Completed` with `error`
  and `errorKind: rate_limit` before it is persisted, so every consumer sees
  an ordinary errored result. The matcher is `rate_limits::is_limit_stop`:
  short, one line, anchored on the limit wording — keep it strict, an
  answer that quotes a notice must not match.
- **Holds** live in `src/provider/rate_limits.rs` (`RateLimits` on the
  provider registry): per account, and per account + model for Claude
  (its weekly caps are per model family). The reset time is read in the
  zone the message names. Holds are stored in `provider_limits` and loaded
  at boot. A limit stop never counts toward the crash or no-progress
  block (`pipeline::crash_counts`).
- **Recovery** is `src/provider/limit_recovery.rs`:
  - workers: the orchestrator defers the card (`defer_for_limit`, which
    also records the wait the board shows) and dispatches it on the first
    tick after the hold ends;
  - chat sessions: the turn is parked in the queue behind a `limit-parked`
    event; `release_due` (5 s tick) or `retry_now` delivers it, writing
    `limit-resumed`;
  - subagents: not parked — the parent is told at once and decides.
- **What the UI reads**: `limit_waits` on the project JSON
  (`worker::budget::project_json`), `GET /api/provider-limits`,
  `POST /api/provider-limits/clear` ("Retry now"),
  `POST /api/sessions/{id}/retry-limit`. Managing agents see
  `waiting_on_limit` in `list_cards` and `limited_until` in `list_models`.
- **Pausing a project is never automatic.** Nothing in the orchestrator,
  budget, crash guard or limit handling pauses a project; they hold or
  block cards. Keep it that way.
- **Every pause and resume records who made it** (`project_status_log`,
  `StatusActor` in `src/routes/projects/mod.rs`). An agent session may
  pause a project, but the project then says so ("Paused by agent session
  …") and `last_status_change` on the project JSON names it. A project's
  `status` is only ever changed through `pause_project_with` /
  `resume_project_with`: `PUT /api/projects/:id` and the MCP
  `update_project` tool route a `status` field there instead of writing
  it. Do not add another path that sets `status` directly.
- A bookkeeping event appended to a session (`auto-pause-cleared`,
  `worker-no-progress`, `limit-*`) must never be read as "the last thing
  that happened in the conversation": look for the last `user` /
  `agent-*` / `interrupt` event instead (see the pending-worker-message
  check in `check_and_spawn_workers`).

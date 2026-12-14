# Manifest Permission Review: the 22 Ported Plugins

Read-only review, 2026-12-14. For each plugin on branch `component-port`, `manifest.json` was checked against the packed component (`peck-plugin inspect dist/<id>.wasm`), and both were checked against the plugin's own source: its host calls, hosts, programs, paths, settings and secrets. All 22 packed manifests match `manifest.json`. The only differences are defaults the packer fills in (`deadline_secs` 15 where the source leaves it out). Paths are relative to `peck-plugins/<id>/` unless stated otherwise.

How the rules are enforced, as used below:

- **Capabilities.** A component may import only the functions of capabilities it requested (`peckboard-plugin-sdk/manifest/src/imports.rs` `check_effective_imports`). A hook subscription needs its payload capability (`manifest/src/hooks.rs`). The TypeScript build imports whole interfaces. The Rust build imports only the functions it calls.
- **`user-authority`.** Core serves an authed route only to a plugin granted it (`src/plugin/manager.rs:1276-1282`). The scoped and trusted host functions also act for a user request only with it (`src/plugin/api/server_host.rs:179-187`). That includes the user-scoped hooks `session.message.before`, `session.prehatch.*` and `session.user.answer`.
- **`lan` and `loopback`.** These are plugin-wide address-class flags. They apply only after a host pattern or origin setting has matched (`peckboard-plugin-runtime/src/network.rs:289-336`).
- **`exec-home-read` and `exec-network`.**
  - `exec-home-read` lets every granted program read the home directory. Only `~/.ssh` and the carve-outs stay closed, so credential stores such as `~/.aws` and `~/.config/gh` are readable (`experiments/sandbox-review.md` finding 12).
  - `exec-network` turns off the socket filter for every granted program. There is no per-program network grant (`port-notes/print-farm.md` core gap 6).
- **Exec audit.** An allowed exec is audited with the first 200 bytes of its raw input JSON (`peckboard-plugin-runtime/src/guard.rs:65-76, 223-231`).

## Summary

| Plugin           | Verdict       | One Line                                                                                                                                                                                                    |
| ---------------- | ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| notifier         | acceptable    | Hosts and origins fit. `lan` and `loopback` are justified by self-hosted ntfy. The four hook capabilities also import write functions it never calls.                                                       |
| session-control  | minimal       | Every capability is called. The public route is a static page. Concurrency 4 is protected by leases.                                                                                                        |
| nginx-manager    | minimal       | One origin setting plus `lan` and `loopback` for a self-hosted Nginx Proxy Manager.                                                                                                                         |
| kaiad-manager    | minimal       | Same shape as nginx-manager.                                                                                                                                                                                |
| opensearch       | minimal       | Same shape. The secret password is read through `optional_secret`.                                                                                                                                          |
| api              | minimal       | Public routes enforce the plugin's own API-key scopes. Nit: `/health` discloses the key count.                                                                                                              |
| chicken-coop     | minimal       | Read-only views plus `answer_question`. Module caches are safe at concurrency 1.                                                                                                                            |
| playwright-video | minimal       | Uses `browser-runs` only.                                                                                                                                                                                   |
| diff-viewer      | minimal       | Runs `git` only, with arguments under a fixed `origin/main:` prefix. Folder file read and write.                                                                                                            |
| project-planner  | minimal       | `sessions-control` is needed by `dispatch_capture` with `clear_first`.                                                                                                                                      |
| pr-review        | minimal       | Every capability is called. No exec and no network.                                                                                                                                                         |
| experts          | minimal       | `questions` is only for the `session.user.answer` payload.                                                                                                                                                  |
| pre-hatcher      | minimal       | `user-authority` without authed routes is still needed: its message hook creates sessions in the user's scope.                                                                                              |
| github-bridge    | acceptable    | `api.github.com` plus a GitHub Enterprise origin. `loopback` only serves tests; drop it.                                                                                                                    |
| graphify         | minimal       | `python3` / `python` with a `paths` read of `~/.local/lib` instead of `exec-home-read`.                                                                                                                     |
| release-testing  | acceptable    | `exec-home-read` works around core gap 1. `node -e` (a general interpreter) is used only for a folder walk.                                                                                                 |
| storyboarding    | minimal       | `files-write` was correctly dropped. `sessions-read` is only for the hook payload.                                                                                                                          |
| ui-gauge         | minimal       | The Rust build imports exactly what it calls. Concurrency 4 is protected by leases.                                                                                                                         |
| ssh-fleet        | acceptable    | `ssh *` because hosts are registered at run time. Every other capability is needed.                                                                                                                         |
| app-manager      | acceptable    | `exec.any`, `exec-home-read` and `ssh *` are each justified. `exec-network` is deliberately absent. Scripts are shell-quoted.                                                                               |
| print-farm       | **too broad** | `http *` plus `lan` and `loopback`, together with `exec-network`, `exec-home-read` and `python3`: its programs can read most of the home directory and reach any host. The HTTP grant does not bind `curl`. |
| homekit          | minimal       | Only the loopback bridge origin and a read of the token file.                                                                                                                                               |

Counts: 16 minimal, 5 acceptable with reason, 1 too broad, 0 functional gaps.

## Checks That Came Back Clean for All 22

- **(c) Calls the manifest does not cover.** None. Every host call in `src/` maps to a requested capability. Every program named in an `exec` call appears in `exec.programs`. Every `read_path` / `write_path` target is under a granted prefix.
- **(e) Secrets.** Every declared secret is read and nothing undeclared is read:
  - notifier: `telegram_bot_token`, `discord_webhook_url` (`src/dispatch.ts:66, 85`)
  - nginx-manager and kaiad-manager: `api_key` (`src/config.rs:60`)
  - opensearch: `password` (`src/config.rs:91`)
  - api: `bootstrap_admin_key` (`src/lib.rs:168`)
  - github-bridge: `github_token` (`src/host.ts:20`)
  - print-farm: `bridge_token` (`src/config.ts:70`)
  - homekit: `bridge_token` (`src/config.ts:76`)
- **(f) Public routes.** Every `/plugin-api/*` route except api's returns a constant page with no host call; core dispatches only declared routes. The pages are in `src/http.ts` `serveHttp` and, for session-control and ui-gauge, `src/page.rs` `serve_public`.
  - api protects every route except `/health` and its static admin assets with its own scoped key check (`src/lib.rs:221-245, 260-283`).
  - app-manager injects its query into the page only after sanitising it (`src/deeplink.ts:38-90`).
- **(g) Page assets and `ui.connect`.** No plugin declares `ui.connect` or `ui.popups`. No page source loads from a CDN or external origin. project-planner's mermaid is bundled and served from its own route (`src/http.ts:54-56`).
- **(h) Shell use.** Only app-manager runs `sh -c`. Values it interpolates are `shQuote`d (`src/deps.ts:139-190`, `src/customApps.ts:478-489`). User-typed or session-suggested commands run only after a person accepts them in the dashboard (`src/customApps.ts:1-34`). No plugin declares `exec.env`, so no deny-listed names are passed.
- **(i) Concurrency above 1.**
  - session-control and ui-gauge: their `static SEQ` counters are protected by a random suffix or an existence check under the engine lease (`session-control/src/page.rs:213-219`, `ui-gauge/src/gauge.rs:213`).
  - ssh-fleet: no module state.
  - print-farm: read-only TTL caches only (`src/config.ts:41`, `profiles.ts:269`, `setup.ts:168`, `slice.ts:191`, `storage.ts:35`), and leases cover the races.
  - homekit: the port notes miss one read cache, `src/config.ts:53` `tokenFile`. It is harmless.

## Per Plugin

### notifier

- **Requested.**
  - Capabilities: `settings`, `secrets` (`telegram_bot_token`, `discord_webhook_url`), `http`, `cards`, `sessions-read`, `questions`, `projects`.
  - Network: hosts `api.telegram.org`, `discord.com`, `discordapp.com`; origin settings `ntfy_url`, `generic_webhook_url`; `lan` and `loopback`.
  - Hooks: 5 notification hooks. Concurrency 1.
- **Findings.**
  - Only `get_plugin_setting` and `http_request` are called (`src/dispatch.ts:12, 28`). `cards`, `sessions-read`, `questions` and `projects` are there only because the hook payload rule requires them.
  - Because TypeScript imports whole interfaces, the component also holds `create-card`, `update-card`, `ask-user`, `answer-question` and the six `sessions-read` functions (`peck-plugin inspect`). Kind (d) in reverse: hook capabilities grant more than the payload. This is a design-level issue; see ranked finding 6.
  - `lan` and `loopback` serve the self-hosted ntfy and webhook settings (`manifest.json:12-13`). The fixed public hosts are also covered by the flags, which is harmless.
- **Recommended change.** None in the manifest. Core or SDK: see ranked finding 6.

### session-control

- **Requested.**
  - Capabilities: `store`, `sessions-read`, `sessions-control`, `sessions-orchestrate`, `sessions-write`, `questions`, `models`, `projects`, `user-authority`.
  - 6 hooks, 1 public and 9 authed routes, 20 tools. Concurrency 4.
- **Findings.** Every capability is called (`src/host.rs:58-80`). The public route returns `PAGE_HTML` only (`src/page.rs:20-34`). The state audit matches the code.
- **Recommended change.** None.

### nginx-manager, kaiad-manager, opensearch

- **Requested.** `settings`, `secrets` (`api_key`, or `password` for opensearch), `http` with origin `base_url`, `lan` and `loopback`. One hook, `mcp.tool.invoke`. Concurrency 1. Deadline 120 s (90 s for opensearch).
- **Findings.**
  - All HTTP goes to `base_url` (`src/host.rs:25`, `src/config.rs:59`). `base_url` is not `plugin_writable`, and the `*_configure` tools no longer write it.
  - The module `SESSION` mutex in nginx-manager and kaiad-manager (`src/mcp_client.rs`) is a per-instance cache, safe at concurrency 1.
- **Recommended change.** None.

### api

- **Requested.**
  - Capabilities: `settings`, `secrets` (`bootstrap_admin_key`), `cards`, `projects`.
  - Hook `http.request.before` with 12 public routes. Concurrency 1.
- **Findings.**
  - Projects, cards and keys all go through `guard()` with scoped keys compared in constant time (`src/lib.rs:233-240, 260-283, 291-325`). `managed_keys` is the plugin-writable store of key hashes.
  - Nit: `GET /plugin-api/v1/health` returns the managed-key count to anyone (`src/lib.rs:368-380`).
  - Nit: CORS is open (`*`), but keys travel in headers rather than cookies, so this is fine.
  - Concurrency 1 is required by the read-modify-write of `managed_keys`.
- **Recommended change.** None in the manifest. Optionally drop `keys` from `/health`.

### chicken-coop

- **Requested.** `cards`, `projects`, `sessions-read`, `questions`, `user-authority`. One public route and 2 authed routes. Concurrency 1.
- **Findings.** All four capabilities are called (`src/host.ts:10, 24, 38, 57, 82, 90`). The module caches are documented and safe at concurrency 1.
- **Recommended change.** None.

### playwright-video

- **Requested.** `browser-runs`, `user-authority`. One public route and 4 authed routes.
- **Findings.** Calls the four `browser-runs` functions (`src/host.ts:59-109`).
- **Recommended change.** None.

### diff-viewer

- **Requested.** `exec` (`git`), `files-read`, `files-write`, `user-authority`. No `exec-network` and no `exec-home-read`.
- **Findings.**
  - The only program is `git` (`src/git.ts:97`).
  - Its arguments use a constant `origin/main:` prefix, so they cannot be read as options (`src/git.ts:228-266`).
  - `write_file` is folder-scoped by core (`src/host.ts:65`).
- **Recommended change.** None.

### project-planner

- **Requested.** `store`, `models`, `sessions-read`, `sessions-write`, `sessions-control`, `files-read`, `files-write`, `user-authority`. 2 public routes (the page and `mermaid.js`).
- **Findings.**
  - `sessions-control` looks unused, but core requires it for `dispatch_capture` with `clear_first` (`src/host.ts:88`; core `src/plugin/api/server_host.rs:533-536`).
  - The `mermaid.js` route serves a bundled constant, not a CDN.
- **Recommended change.** None.

### pr-review

- **Requested.** `store`, `projects`, `models`, `sessions-read`, `sessions-write`, `sessions-orchestrate`, `user-authority`.
- **Findings.** Every capability is called (`src/host.ts:17-124`). No exec: agents run `git` and `gh` in their own sessions.
- **Recommended change.** None.

### experts

- **Requested.** `store`, `sessions-read`, `sessions-write`, `files-read`, `questions`, `user-authority`. Hook `session.user.answer`.
- **Findings.**
  - `questions` is only for the hook payload.
  - `user-authority` is needed both for the authed routes and for the user-scoped hook.
- **Recommended change.** None.

### pre-hatcher

- **Requested.**
  - Capabilities: `store`, `sessions-read`, `sessions-write`, `sessions-control`, `questions`, `user-authority`.
  - Hooks: `session.message.before`, `session.prehatch.answer`, `session.prehatch.cancel`, `mcp.tool.invoke`. No routes.
- **Findings.**
  - `user-authority` has no authed route, but it is needed: `create_session` / `dispatch_capture` inside `session.message.before` run on the user's scope, and only `user-authority` makes that scope effective (`server_host.rs:179-187`).
  - `sessions-control` is used by `terminate_agent` (`src/host.ts:95`).
  - `sessions-read` is only for the hook payload. The `get_answer` wrapper is unused, but it shares the `questions` capability with the `ask_user` call.
- **Recommended change.** None.

### github-bridge

- **Requested.**
  - Capabilities: `store`, `settings`, `secrets` (`github_token`), `http`, `cards`, `user-authority`.
  - Network: host `api.github.com`; origin `github_api_base`; `lan` and `loopback` (`manifest.json:12-13`).
- **Findings.**
  - Requests go only to `apiBase` (`src/hook.ts:52, 66-82`; `src/tools.ts:47`).
  - `lan` is justified by GitHub Enterprise Server on a private address.
  - `loopback` is justified only by "or tests" (port notes), and consent pre-ticks it.
- **Recommended change.** Drop `loopback`. The smoke fixture can still be granted it, or can run against an origin on a LAN address.

### graphify

- **Requested.**
  - Capabilities: `exec` (`python3`, `python`), `files-read`, `paths` (`~/.local/lib`, read), `sessions-read`, `sessions-write`, `settings`, `store`, `user-authority`.
  - Deadline 610 s.
- **Findings.**
  - `paths` is never called as a function. It is the program read grant for the user site-packages, which is what the plan asks for instead of `exec-home-read`.
  - No `exec-network`; the pip install degrades cleanly.
- **Recommended change.** None.

### release-testing

- **Requested.** `store`, `projects`, `models`, `exec` (`git`, `node`), `exec-home-read`, `sessions-orchestrate`, `sessions-read`, `cards`, `user-authority`.
- **Findings.**
  - `exec-home-read` (`manifest.json:12`) is a workaround for core gap 1. The sidebar page has no folder scope, so the run's repository is outside the caller's folder.
  - With it, `node -e <WALK> <folder>` (`src/git.ts:208`), a general interpreter, can read `~/.aws`, `~/.config/gh` and the rest of the home directory. It has no network, and the plugin has no `http`. Anything it reads can still reach agent sessions through `orchestrate_send`.
  - `git` is run with `-C <dir>` and `--end-of-options` (`src/git.ts:77, 263, 273`).
  - Nit: the default 15 s deadline is shorter than the 60 s `git` timeout and the 30 s `node` timeout (`src/git.ts:77, 208`), so a slow walk is killed by the deadline.
- **Recommended change.**
  - Replace the `node` walk with `git` alone (e.g. `git -C <folder> rev-parse --show-toplevel` plus a `find -maxdepth N -name .git`), and remove `node` from `exec.programs`.
  - Drop `exec-home-read` once C1 adds exec in a named Peckboard folder (port-notes core gap 1).

### storyboarding

- **Requested.** `store`, `files-read`, `projects`, `models`, `sessions-orchestrate`, `sessions-read`, `user-authority`.
- **Findings.** `files-write` was correctly dropped. `sessions-read` is only for the hook payload. The page sends its own strict CSP.
- **Recommended change.** None.

### ui-gauge

- **Requested.** `store`, `sessions-read`, `sessions-write`, `projects`, `models`, `user-authority`. Concurrency 4.
- **Findings.**
  - `sessions-read` is only for the hook payload. The Rust component does not import it at all (`peck-plugin inspect`).
  - The lease covers every multi-document write.
- **Recommended change.** None.

### ssh-fleet

- **Requested.** `store`, `settings`, `ssh` (`*`), `ssh-keys`, `user-authority`. Terminal hooks. Concurrency 4. Deadline 610 s.
- **Findings.**
  - All four SSH functions and `ssh_key_list` are called (`src/host.ts:103-140`).
  - `*` is unavoidable with the current vocabulary: hosts are registered at run time. The operator can narrow it.
- **Recommended change.** None in the manifest. Core idea: an `ssh` grant bound to hosts the operator added through the dashboard. Out of scope here.

### app-manager

- **Requested.**
  - Capabilities: `store`, `exec.any`, `exec-home-read`, `paths` (read of `/var/lib/{dpkg,apt,rpm,pacman,flatpak}` and `/var/cache/apt`), `ssh` (`*`), `ssh-keys`, `sessions-read`, `sessions-write`, `models`, `user-authority`.
  - No `exec-network`. Concurrency 1. Deadline 300 s.
- **Findings.**
  - `exec.any` is used for `sh -c` scripts (`src/host.ts:45-52`). A named-program grant would have to be `sh`, which is the same thing.
  - `paths` is the read grant for package databases; no path function is called.
  - `exec-home-read` (`manifest.json:11`) does two jobs: it sets `HOME` to the real home and lets probes find apps installed under it. As a side effect, every probe can read the home directory's credential stores.
  - Combined with `ssh *`, the plugin's code could read `~/.aws` and send it over SSH. Leaving out `exec-network` was the right call.
  - Nit: `src/deeplink.ts:97` returns before the "function replacement" fix on lines 100-101, which is therefore dead code. It cannot be exploited: inputs are limited to `[a-z0-9._+-]` and `[A-Za-z0-9 ._-]`.
- **Recommended change.**
  - Keep the set.
  - Core idea: separate "`HOME` is the real home" from "read the whole home". Then app-manager could swap `exec-home-read` for `paths` reads of `~/.local/bin`, `~/.local/lib`, `~/.local/share` and the npm / nvm prefixes.
  - Remove the unreachable lines in `deeplink.ts`, or the early return.

### print-farm

- **Requested.**
  - Capabilities: `store`, `settings`, `secrets` (`bridge_token`), `http`, `exec`, `exec-network`, `exec-home-read`, `paths`, `questions`, `user-authority`.
  - Network: hosts `127.0.0.1:7781` and `*`; origin `bridge_url`; `lan` and `loopback` (`manifest.json:79-82`).
  - Programs: `curl`, `orca-slicer`, `unzip`, `grep`, `head`, `tail`, `dd`, `rm`, `cp`, `mv`, `python3`, `sleep` (`manifest.json:96-97`).
  - 15 path prefixes. Schedule `slice-jobs` every 5 s. Concurrency 4. Deadline 600 s.
- **Findings.**
  - **Every program can read the home directory and reach any host.** `exec-network` and `exec-home-read` (`manifest.json:14-15`) apply to all 12 programs, so `curl` and `python3` (a general interpreter) can read most of the home directory and connect anywhere. That includes another plugin's credentials, such as `~/.config/homekit-bridge/token`, and loopback daemons.
  - **Narrowing the HTTP grant does not bind `curl`.** The port notes offer narrowing the `http` grant to the printers' hosts as the mitigation. It does not apply to the curl back end: `needsCurl` sends uploads, binary responses and self-signed printers through `curl --url <printer url>` (`src/transport.ts:62-84, 118`), which the network guard never sees.
  - **`python3` is optional.** It is used only by the 3MF strip (`src/threemf.ts:43`), which falls back to slicing the original file.
  - **`exec-home-read` exists only to set `HOME`.** App Manager's wrapper is written with a literal `$HOME` (`peck-plugins/app-manager/src/catalog.ts:191`), and `AppRun` under `~/.local/share/orca-slicer` is already granted read through `paths`.
  - **`http *` with `lan` and `loopback` reaches every local service** through brokered HTTP. That includes Peckboard's own port and other plugins' bridges, such as homekit-bridge on 7782. `127.0.0.1:7781` is redundant next to `*`.
  - **Printer credentials are put in curl's argv** (`src/transport.ts:71-72`: `-H "X-Api-Key: …"`, `--digest -u user:pass`). Other sandboxed programs can read them from `/proc/<pid>/cmdline` (sandbox-review finding 11). An allowed exec's audit row can also hold up to 200 bytes of that argv (`guard.rs:65-76`).
- **Recommended change (in order).**
  1. Remove `python3` from `exec.programs`. Do the 3MF strip with `unzip` / `zip`, or drop the feature.
  2. Change App Manager's orca wrapper to write the expanded home path at install time. Then drop `exec-home-read` and keep the existing `paths` read of `~/.local/share/orca-slicer`. Verify that OrcaSlicer slices with `HOME` set to the temp directory, since it gets the profiles passed explicitly.
  3. Pass curl's credentials through a config file in the storage tmp dir (`curl -K <file>`), not argv.
  4. Drop the redundant `127.0.0.1:7781`.
  5. Core, to remove `*` and `exec-network`:
     - gap 1: an origin grant from a `string_list` setting, i.e. the printer list;
     - gap 4: binary bodies and per-origin self-signed TLS in the broker, so `curl` can go;
     - gap 6: network per program.

### homekit

- **Requested.**
  - Capabilities: `settings`, `secrets` (`bridge_token`), `http`, `paths` (`~/.config/homekit-bridge`, read), `user-authority`.
  - Network: host `127.0.0.1:7782`; origin `bridge_url`; `loopback`, no `lan`. Concurrency 4.
- **Findings.**
  - All HTTP goes to `cfg.url` (`src/bridge.ts:51`, `src/config.ts:77`). The token file is read through `read_path` (`src/host.ts:18`). Hue and HomeKit traffic goes through the bridge.
  - The state audit omits `src/config.ts:53` `tokenFile`, a harmless 30 s read cache.
- **Recommended change.** None.

## Ranked Findings

1. **print-farm: its programs can read the home directory and reach any host** (`manifest.json:14-15, 96`). `exec-network` with `exec-home-read` applies to `curl` and `python3`, so they can read home credentials, including other plugins' tokens, and reach any address. Narrowing the HTTP grant does not bind `curl` (`src/transport.ts:118`). Narrow it now: drop `python3`; drop `exec-home-read` via the App Manager wrapper fix (`app-manager/src/catalog.ts:191`). Remove `exec-network` after core gaps 4 and 6.
2. **print-farm: `http *` with `lan` and `loopback`** (`manifest.json:79-82`). Brokered HTTP can reach any loopback service, Peckboard's own port and other plugins' bridges included. Needs core gap 1 (a list origin setting) before it can narrow. Drop the redundant `127.0.0.1:7781` now.
3. **print-farm: printer credentials in curl's argv** (`src/transport.ts:71-72`). Other sandboxed programs can read them from `/proc` (sandbox finding 11), and up to 200 bytes can land in the audit row (`guard.rs:65`). Use `curl -K <file>`.
4. **app-manager: `exec.any` + `exec-home-read` + `ssh *`.** Each is justified, but together every `sh -c` probe can read home credential stores, and the plugin can SSH anywhere. Core follow-up: a real `HOME` without a whole-home read, so `paths` prefixes can replace `exec-home-read`.
5. **release-testing: `exec-home-read` + `node`** (`manifest.json:12, 20`; `src/git.ts:208`). A general interpreter with a whole-home read, used for a folder walk. Replace the walk with `git` / `find` and drop `node`. Drop `exec-home-read` after C1's folder-scoped exec.
6. **Design: hook payload capabilities import write functions** (TypeScript builds). The TypeScript plugins that need a capability only for a hook payload are notifier, experts, pre-hatcher, release-testing and storyboarding. Their components still import every function of that interface, e.g. notifier's `create-card`, `update-card`, `answer-question` and `ask-user`. Fix one of two ways: an SDK build that imports only the functions the code references, or a core "hook payload only" grant.
7. **github-bridge: `loopback` is for tests only** (`manifest.json:13`), and consent pre-ticks it. Drop it.
8. **Nits.**
   - app-manager `src/deeplink.ts:97`: dead code after an early return.
   - api `src/lib.rs:368`: `/health` discloses the key count.
   - release-testing: the default 15 s deadline is shorter than its 60 s and 30 s program timeouts.
   - homekit: the state audit misses `src/config.ts:53` `tokenFile`.

## Functional Gaps

No call in any plugin's code is denied by its own manifest. The denials below are deliberate, documented in the port notes, and shown to the user:

- homekit: a bridge on another LAN machine (no `lan`).
- notifier: a Discord webhook on a host other than `discord.com` / `discordapp.com`.
- graphify: the pip self-install (no `exec-network`).
- app-manager: the docker and `systemctl --user` probes and removals (no `exec-network`).
- release-testing: a repository outside the home directory (core gap 1).
- print-farm:
  - `orca-slicer` outside Peckboard's `PATH` (core gap 5);
  - self-installs;
  - `xvfb-run`.

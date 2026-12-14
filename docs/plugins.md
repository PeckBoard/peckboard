---
title: Plugins
nav_order: 7
has_children: true
---

# Plugins

A _plugin_ is a WebAssembly component PeckBoard loads to add tools, pages, and behaviors without changing the core binary — for example a diff viewer on every project, or SSH tools for a fleet of servers. Plugins install in a couple of clicks from a built-in registry, and none of a plugin's code runs until you grant it access on a consent screen. A plugin can then do only what it asked for and you allowed; everything else is refused and written to its audit log. This page covers installing plugins, what each permission means, and the plugins in the official registry; each one has its own page with a screenshot, its MCP tools, and its settings. [Session Hooks]({{ "/session-hooks.html" | relative_url }}) maps the points where a plugin can hook into a running session, the [Plugin Author Guide]({{ "/plugin-authors.html" | relative_url }}) explains how to write one, and the [MCP Server Catalog]({{ "/mcp-servers.html" | relative_url }}) lists the external tool servers the registry can configure alongside plugins.

## Installing and Updating

Open Settings → Plugin Registry to browse the registry. Installing downloads the plugin into the data directory, verifies its checksum and that your PeckBoard version is new enough, and checks the plugin without running it: what it asks for is read from the file itself, and a plugin whose code could reach more than it asks for is refused. The consent screen then opens. Allow it (all or part of what it asks for) to switch it on, or deny it to keep it installed and switched off. You can come back later through Settings → Plugins → the plugin → **Review access…** (or **Change access…** once it runs). An agent session owned by an admin can install or update a plugin with the `upgrade_plugin` tool; the consent rules below still apply.

![The plugin registry's Browse tab listing installable plugins and MCP server templates, with search, kind, and category filters]({{ "/assets/screenshots/plugins/registry.png" | relative_url }})

```mermaid
graph LR
  R[Registry] -->|download + verify + check| P[Installed, waiting for consent]
  P -->|you allow all or part| A[Running]
  P -->|you deny| D[Switched off]
  A -->|update asks for more| U[Switched off until you accept]
  U -->|you accept| A
```

Only admins see the consent screen. It appears by itself, once per page load, for each plugin that waits for a decision; **Later** puts it off.

## The Consent Screen

The screen lists everything the plugin asks for in plain words, each with a tick box. Ticked is what the plugin gets.

| On the screen                                | Capability             | What it allows                                                                                                                                                                    |
| -------------------------------------------- | ---------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Keep its own data                            | `store`                | Save and read its own records in PeckBoard                                                                                                                                        |
| Read its settings                            | `settings`             | Read its own settings; change only those its manifest marks as its own (never a secret or an address it connects to)                                                              |
| Read secret settings                         | `secrets`              | Read the listed secret settings (API keys, passwords). Needs "Read its settings"                                                                                                  |
| Connect to the internet                      | `http`                 | Send web requests through PeckBoard to the listed places only (below)                                                                                                             |
| Run programs                                 | `exec`                 | Run the listed programs on this computer, confined as described in [Programs a Plugin Runs](#programs-a-plugin-runs)                                                              |
| Run any program                              | `exec.any`             | Run any program on this computer, confined the same way                                                                                                                           |
| Let its programs use the network             | `exec-network`         | Programs it runs may open network connections: every program, or only those listed under "Programs that may connect" (the others run without network). Needs a program permission |
| Let its programs read your home folder       | `exec-home-read`       | Programs may read your whole home folder (not `~/.ssh` or the PeckBoard and Tailscale settings). Needs a program permission                                                       |
| Show its programs your real home folder      | `exec-real-home`       | Programs see your real home folder as `HOME`; in it they still read only the paths granted under "Use files outside projects". Needs a program permission                         |
| Run its programs in your Peckboard folders   | `exec-folders`         | Run its programs in any Peckboard folder you pick, reading that folder (not changing it). Needs a program permission                                                              |
| Give its programs your environment variables | `exec-user-env`        | Programs get the custom variables set in PeckBoard, which can hold keys. Needs a program permission                                                                               |
| Read project files                           | `files-read`           | Read files in the folder of the session that uses it                                                                                                                              |
| Change project files                         | `files-write`          | Write files in the folder of the session that uses it                                                                                                                             |
| Use files outside projects                   | `paths`                | Read, write or list the listed paths, each with a mode                                                                                                                            |
| Connect over SSH                             | `ssh`                  | Open SSH connections to the listed hosts                                                                                                                                          |
| Use your SSH keys                            | `ssh-keys`             | Sign in to SSH hosts with keys from the PeckBoard vault; the key itself never reaches the plugin. Needs "Connect over SSH"                                                        |
| Read sessions                                | `sessions-read`        | Read sessions, their messages and events, **in all folders**                                                                                                                      |
| Create and change sessions                   | `sessions-write`       | Create sessions, change their instructions and send them work                                                                                                                     |
| Control sessions                             | `sessions-control`     | Interrupt, stop, clear, change the model of and message sessions. Its MCP tools are never offered to worker sessions                                                              |
| Run worker sessions                          | `sessions-orchestrate` | Start and steer worker sessions with nobody watching                                                                                                                              |
| Ask and answer questions                     | `questions`            | Ask you questions and answer the questions sessions ask                                                                                                                           |
| Read and change cards                        | `cards`                | List, create and update project cards                                                                                                                                             |
| See projects and folders                     | `projects`             | List your projects and folders                                                                                                                                                    |
| See the model list                           | `models`               | Read which AI models are available (no credentials)                                                                                                                               |
| Read browser runs                            | `browser-runs`         | Read the recorded browser test runs                                                                                                                                               |
| Act as the signed-in user                    | `user-authority`       | On its own pages, act with the rights of whoever is signed in. Its signed-in pages are not served without it                                                                      |

Parameters appear as tick boxes under their permission: each internet host (`*` reads "any host", `*.example.com` "any host under example.com"), "the address in its setting `base_url`" (the plugin may reach only the address you type into that setting), "the addresses listed in its setting `printer_addresses`" (a list setting the manifest names under `origin_list_settings`: the plugin may reach only the addresses you list there, one per entry), "this computer" (loopback) and "your local network" (LAN), each program, each program that may connect ("Programs that may connect: curl", when the manifest names them under `exec.network_programs`), each path (with a choice of read and write, read only, or write only), each SSH host, each secret setting.

Under **What It Adds** the screen also shows what the plugin brings rather than what it may do: its agent tools, public routes ("anyone who can reach this server, without signing in"), signed-in routes, pages (and whether they may open pop-up windows), other sites its pages may fetch from, schedules ("`sync` every 5 min"), the events it listens to, how many calls it may run at once (a **Calls at once** menu you can lower), and its memory and time limits.

A plugin's pages load scripts, styles and images only from PeckBoard and fetch data only from PeckBoard and the sites listed under "Its pages may also fetch from". That is not a wall: a page can still send what it shows to another site by opening that site in its frame (or in a new window, when it may open pop-ups). Treat a page like the plugin itself: it sees what the plugin sees.

The plugin's own description appears below the permission list, in a separate quoted box labelled "In its own words (written by the plugin, not by Peckboard)". It is shortened to 300 characters and stripped of control and text-direction characters. Nothing in it changes what the plugin may do: only the tick boxes above do.

A permission followed by "(only to receive event details; it cannot use them)" is one the plugin's manifest marks `hooks_only`: it is asked for only so the plugin's event hooks receive their details (for example a card that changed step), and the plugin cannot call any of its functions. PeckBoard refuses to install a plugin built to call one, and refuses such a call at run time. Unticking it is honoured: the events that need it are then not delivered to the plugin at all (recorded once in the audit log). The same holds for every capability an event's details need. Read every other line as "can", not "does".

### Narrowing a Grant

Untick anything you do not want to give: a whole permission, a host, a program, a path, an SSH host or a secret, or lower the mode of a path. The screen notes that the selection is narrower than the request. The plugin runs with what you ticked; a call that needs something else fails, and the refusal appears in its audit log. A permission that only refines another one (for example "Use your SSH keys") is greyed out while its parent is unticked. If the server refuses a selection, the error shows in the dialog and nothing changes.

Ten requests amount to broad access, so a first consent opens with them **unticked**, each with a one-line warning: internet host `*` (any host), an internet host pattern covering a whole top-level domain or public suffix (`*.com`, `*.co.uk`), "your local network" (`lan`), "Run any program" (`exec.any`), "Let its programs read your home folder" (`exec-home-read`), "Let its programs use the network" (`exec-network`) when it names no programs (with "Programs that may connect" it is narrow and starts ticked), a path at or above your home folder (`~`, `/`, `/home`, `/Users`, `/root`), SSH host `*` or an SSH pattern covering a whole top-level domain, and, where it appears, "Allow unsandboxed". Tick one only if the plugin needs it; everything else starts ticked. **Change access…** starts from the grant in force ("Allow unsandboxed" is never sent where this system has a sandbox: the box is not shown there). Lowering only **Calls at once** also counts as allowing less.

A plugin running with less than it asked for shows **Running with reduced permissions** on its row in Settings → Plugins (hover it for what was left out) and in its details, which list the missing items under **Asked for but Not Granted**. A refusal caused by an unticked `*` says so: "not granted: network host '\*' (any host), which the plugin requested" (or "SSH host '\*'"), and a program's reply names the program permissions you left out (for example "not granted: exec-network (programs cannot open network connections)").

To change a grant later, open Settings → Plugins → the plugin → **Change access…**. **Deny** (or **Revoke**) switches the plugin off; it stays installed.

### Updates That Ask for More

When an installed plugin updates (from the registry, the `upgrade_plugin` tool, or **Update** on the Plugins screen), PeckBoard compares what the new version **asks for** with what the previous version asked for (not with what you granted):

- **It asks for more** when its request adds anything, item by item: a permission; an internet host (one not covered by a pattern asked for before), an address setting or address-list setting, "this computer" or "your local network"; a program, a program that may connect, an environment variable name passed to programs; a path, or a wider mode for a path; an SSH host pattern; a secret setting; a public or signed-in web address; an event it listens to; a schedule, or a shorter interval for one; a site its pages may fetch from; pop-up windows; a higher **Calls at once**, a longer time per call or more memory. Dropping a list of "Programs that may connect" while still asking to let its programs use the network counts as asking for more too (every program could then connect), and so does a permission that stops being "only to receive event details".
- Such an update is **switched off until you accept**. The consent screen is titled "Update to … asks for more access"; **New in This Version** lists every added item, and the same items carry a "New" tag in the full list. What the previous version already asked for keeps your earlier choice: what you allowed stays ticked, what you left out stays unticked. Only new items take the first-consent default (broad ones unticked). **Accept update** switches it back on.
- An update that asks for nothing new keeps running with your grant, narrowed to what it still asks for: removing or narrowing something never needs you, and a grant you narrowed yourself is not a reason to ask again.
- One exception: a grant holding a broad item (internet or SSH host `*` or a whole top-level domain, "Run any program", "read your home folder", "use the network" for every program, a path at or above your home folder, "Allow unsandboxed") is never carried over to a new version silently. The update waits for you, and those items start unticked until you tick them again. "Your local network" is broad at a first consent but, once allowed, carries over.
- A grant made before PeckBoard recorded what each version asked for is compared with the grant itself on its first update (every permission asked for must be granted); from then on the rule above applies.
- A plugin file changed on disk by anything other than an install from PeckBoard is treated as a new plugin and waits for consent.

## The Audit Log

Every refused call of a plugin, and every network, program, SSH, file-path and session-control call it was allowed to make, is recorded. Open Settings → Plugins → the plugin → **Audit log**: newest first, 50 per page (**Load older** for more), filtered by **Everything**, **Refused only** or **Allowed only**. Each row shows Refused or Allowed, the permission in plain words, the time, what was asked (for example the host or program), and the plugin function and event it came from. A program row names the program, the number of arguments, whether it could use the network (when the plugin has "Let its programs use the network"), the working directory or PeckBoard folder the plugin chose and the names of the files it handed the program (`program 'git', 7 arguments, working directory /home/me/repo`, `program 'curl', 4 arguments, network allowed`, `program 'git', 3 arguments, in folder /srv/shop (id …)`), never the argument values or file contents, which may hold passwords. Changes an admin makes to a plugin's address settings or secret settings are recorded too (secret values are not).

Entries are deleted after 30 days by default: Settings → Retention → **Plugin audit log — max age (days)** (0 keeps them forever).

## Programs a Plugin Runs

A plugin itself runs inside WebAssembly and cannot touch files, the network or programs except through PeckBoard. A program it is allowed to start (`exec`, `exec.any`) is a real process, so PeckBoard confines it with the operating system's sandbox. On Linux, a plugin's program:

- reads only system locations (`/usr`, `/etc`, `/opt`, …), its own executable, the folder of the session that used the plugin, and granted paths; your home folder only with "read your home folder", and even then not `~/.ssh` or the PeckBoard and Tailscale settings;
- gets a private temporary folder as its home folder (`HOME`), unless you allowed "read your home folder" or "Show its programs your real home folder"; the latter shows the real path, so programs that look under `$HOME` find their files, but reads stay limited to the granted paths;
- writes only to a private temporary directory (deleted after the call), the session's folder and granted write paths; never to PeckBoard's data directory;
- gets a clean environment: no values from PeckBoard's own environment, only what the plugin passes explicitly (names that change how programs load or connect, such as `LD_*`, `PATH`, proxies, `GIT_*`, `SSH_*`, are refused) and your custom variables only with "your environment variables";
- has no network unless you allowed "Let its programs use the network", and then only if it is one of the "Programs that may connect" when the plugin names them (the others run without network);
- cannot detach from the call: everything it starts is stopped when the call ends or runs out of time;
- cannot use device controls (`ioctl`) on devices it opens.

A program starts in the folder of the session that used the plugin. A plugin may start it in another folder only inside a path you granted or, with "Run its programs in your Peckboard folders" (`exec-folders`), in a PeckBoard folder the call names (the program may then read that folder, not change it), and never in your home directory, `/` or a folder above your home directory. A plugin cannot run programs for a session whose folder is your home directory or `/` (or when a granted write path is one of those), because shell start-up files would become writable.

A plugin can hand a program small files that exist only for that run (in the private temporary folder, readable only by PeckBoard's user, deleted afterwards), so a password can reach a program without appearing on its command line.

The consent screen's **Its Programs on This System** section shows, for a plugin that asks to run programs, the sandbox in use, the platform, and two lists:

- **Not enforced on this system**: parts of the list above that this computer cannot enforce. They are still asked for, but a program could do these things.
- **Always true**: limits that stay open by design: programs can see the list of running processes and their command lines (including any password written on a command line), and with "read your home folder" they can read saved logins in your home folder.

### What "Not Enforced on This System" Means per Platform

| System                                   | Programs a plugin runs                                                                                                                                                                                                                                                            |
| ---------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Linux with Landlock, x86-64 or AArch64   | Sandboxed. File rules need Landlock ABI 1 (kernel 5.13); "cannot truncate read-only files" ABI 3 (6.2); "cannot signal other processes" ABI 6 (6.12). Network and process-group rules come from a seccomp filter and are enforced at every ABI. Device controls need ABI 5 (6.10) |
| Linux with Landlock, other architectures | Sandboxed for files. No seccomp filter: TCP needs ABI 4 (6.7), abstract Unix sockets ABI 6, path-named Unix sockets ABI 9, UDP ABI 10; other socket kinds and "cannot detach from the call" are listed as not enforced                                                            |
| Linux without Landlock (or disabled)     | No sandbox: programs are refused unless you allow unsandboxed                                                                                                                                                                                                                     |
| macOS                                    | No sandbox: programs are refused unless you allow unsandboxed                                                                                                                                                                                                                     |
| Windows                                  | No sandbox: programs are refused unless you allow unsandboxed                                                                                                                                                                                                                     |

Whether Landlock is available depends on the kernel and its configuration (the active security modules must include `landlock`); the consent screen shows the ABI it found.

### Allow Unsandboxed

Where no sandbox exists, the consent screen shows one more tick box: **Allow unsandboxed: full access**. Ticked, the plugin's programs run as PeckBoard's own user with everything that user can reach: every file, the network, PeckBoard's data directory and SSH keys. Tick it only for a plugin you would trust with your account. Without it, the plugin's program calls fail and the refusal is in its audit log; the rest of the plugin works.

## Plugin Settings

Plugins that need configuration declare settings; PeckBoard renders a form for them on Settings → Plugins — click the plugin's row — and stores values per plugin. Secret settings (API keys, passwords) show as password fields and are never shown again. Settings that hold an address the plugin connects to (or a list of such addresses, such as Print Farm's **Printer addresses**), and secret settings, can be changed only here, by an admin: the plugin cannot change them itself, so it cannot point itself at another server. A new address takes effect with the plugin's next request.

Registries are static JSON files. This release reads `registry-v2.json` (`schema_version` 2): the default `PeckBoard/plugins` repository points there, an `owner/repo` entered on the Repositories tab resolves to `https://raw.githubusercontent.com/<owner>/<repo>/main/registry-v2.json`, and the `PECKBOARD_PLUGIN_REGISTRY_URL` environment variable must name a v2 file too. A repository that only serves the old `registry.json` is listed as "Old format" and offers nothing to install.

<details markdown="1">
<summary>Where plugins live</summary>

Installed plugins are single `.wasm` files in `<data-dir>/plugins/components/`; compiled copies are cached in `<data-dir>/plugins/cache/`. Your decision is stored with the checksum of the exact file you approved. Uninstalling deletes the file, the decision and the plugin's settings, so a reinstall starts clean. `session-control` is built into the binary and always has the access it asks for; it is switched on and off from the registry like the bundled providers.

One historical note: the standard worker tools (file reading and editing, search, git, web fetch, `run_command`, `run_tests`, `math`) were once a plugin called `common-tools` but are now part of core — every session has them with nothing to install.

</details>

## Upgrading from the Old Plugin System

PeckBoard 0.2.0 replaced the plugin system. Plugins built for earlier versions do not load any more.

- **Legacy plugins.** On the first start, old plugin files move from `<data-dir>/plugins/` to `<data-dir>/plugins/legacy/`. Settings → Plugins lists each one as **Needs update** with an **Update** button: it installs the new version from the registry and opens the consent screen. So each plugin needs one update and one consent. **Remove** deletes the old file.
- **Broad items start unticked after the update too.** The consent screen of a legacy update follows the [same defaults](#the-consent-screen): broad requests open unticked. [SSH Fleet](plugins/ssh-fleet.html) (SSH to any host) and [App Manager](plugins/app-manager.html) ("Run any program" and SSH to any host) therefore stay partly refused until you tick those items: SSH Fleet refuses every host, App Manager every local check and every remote target. Tick them at consent, or later in Settings → Plugins → the plugin → **Change access…**.
- **Settings and data are kept.** Values in Settings → Plugins, everything plugins stored, and session data they attached survive the upgrade unchanged and are used by the new version.
- **`config.json` plugin blocks are no longer read.** Values under `plugins.<id>.config` in `config.json` are ignored; enter them in Settings → Plugins once.
- **The `*_configure` tools are replaced by Settings.** `npm_configure` (Nginx Proxy Manager), `kaiad_configure` (Kaiad) and `opensearch_configure` (OpenSearch) still exist but change nothing; they tell the agent to configure the plugin in Settings, where an admin sets the address and credentials.
- **Downgrading is unsupported.** An older PeckBoard cannot load the new plugins. Back up the data directory before upgrading. If you must go back anyway: stop PeckBoard, move the files from `<data-dir>/plugins/legacy/` back to `<data-dir>/plugins/`, then start the older version. Plugins installed with the new version are not seen by the old one.

## Providers Are Not Sandboxed

The AI providers (Claude, Codex, Cursor, Gemini, Grok, Kimi, Antigravity, Ollama, OpenAI-Compatible, Mock) appear on the same screens but are not WebAssembly plugins: they are trusted native code, compiled into PeckBoard or installed as signed native packages, and run outside the permission model above. Settings → Plugins marks them **Trusted native code, not sandboxed**. The [Providers]({{ "/providers.html" | relative_url }}) page covers them.

## What Each Plugin Adds

Every plugin in the official registry. The name links to the plugin's page, which lists its MCP tools, settings, permissions, and prerequisites.

| Plugin                                                   | What it adds                                                                                        | MCP tools |
| -------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | --------- |
| [App Manager](plugins/app-manager.html)                  | Install and remove developer apps on the host and SSH targets, with a dashboard                     | 7         |
| [Chicken Coop](plugins/chicken-coop.html)                | A 3D chicken run visualizing every live session as a bird                                           | —         |
| [Diff Viewer](plugins/diff-viewer.html)                  | A side-by-side diff and editor for every repo in the folder, on projects and sessions               | —         |
| [GitHub Bridge](plugins/github-bridge.html)              | GitHub issues synced with kanban cards, PR links, auto-close on done                                | 4         |
| [Graphify](plugins/graphify.html)                        | A queryable code knowledge graph per repo, with a visualizer page                                   | 3         |
| [HomeKit](plugins/homekit.html)                          | HomeKit Wi-Fi/Ethernet accessories and Philips Hue lights, rooms and scenes, from a page and agents | 13        |
| [Kaiad](plugins/kaiad.html)                              | Kaiad control-plane access from any session                                                         | 4         |
| [Nginx Proxy Manager](plugins/nginx-proxy-manager.html)  | Nginx Proxy Manager control from any session                                                        | 4         |
| [Notifier](plugins/notifier.html)                        | Lifecycle events forwarded to ntfy, Telegram, Discord, and webhooks                                 | —         |
| [OpenAI-Compatible Provider](plugins/openai-compat.html) | A provider, not a plugin: any `/v1/chat/completions` endpoint as an AI provider                     | —         |
| [OpenSearch](plugins/opensearch.html)                    | Query and manage an OpenSearch or Elasticsearch-compatible cluster                                  | 8         |
| [PR Review](plugins/pr-review.html)                      | Parallel multi-model branch reviews, triaged and posted to the GitHub PR with your decision         | 14        |
| [Print Farm](plugins/print-farm.html)                    | 3D printer fleet control (Klipper, OctoPrint, Prusa, Bambu) with OrcaSlicer slicing and 3D preview  | 9         |
| [Playwright Tests](plugins/playwright-tests.html)        | Replay of recorded browser test runs, with MP4 export                                               | —         |
| [Pre-hatcher](plugins/pre-hatcher.html)                  | Opt-in enrichment of chat messages with repository context before the main model sees them          | 1         |
| [Project Planner](plugins/project-planner.html)          | A project definition built by interview, one question per slide                                     | 5         |
| [Public API](plugins/api.html)                           | A public REST API with scoped API keys                                                              | —         |
| [Session Control](plugins/session-control.html)          | Built in: tools for controlling other sessions, plus goal-driven orchestrators                      | 14        |
| [SSH Fleet](plugins/ssh-fleet.html)                      | A registry of SSH hosts, remote command and file tools, and a live dashboard                        | 10        |
| [UI Gauge](plugins/ui-gauge.html)                        | UI design scoring against user-ranked baselines, with a learned style prompt                        | 4         |

## MCP Server Catalog

Besides plugins, the registry lists ready-made MCP server entries — over a hundred external tool servers such as Playwright, GitHub, Postgres, and Figma that sessions can talk to directly. Adding one from the registry configures it without hand-writing the server command or URL. The full list, grouped by category, is on the [MCP Server Catalog]({{ "/mcp-servers.html" | relative_url }}) page.

To use MCP servers outside PeckBoard — from scripts or a chat bot — install [mcpx]({{ "/mcpx.html" | relative_url }}) from App Manager. It is a command-line MCP client and local gateway that reads the `mcp.json` format used by Claude, Cursor, and VS Code (not the servers configured in PeckBoard) and handles OAuth. It can also call PeckBoard's own tools through an External Access client.

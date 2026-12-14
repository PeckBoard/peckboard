---
title: App Manager
parent: Plugins
nav_order: 11
---

# App Manager

App Manager lists, installs, and removes common developer applications — git, Claude Code, cursor-agent, Ollama, Node.js, Docker, ripgrep, Python, pip — on the PeckBoard host and on any configured SSH host, from a dashboard with live job progress and a package dependency graph.

![The App Manager dashboard: the app grid with installed states and versions, a target picker, and the dependency bar]({{ "/assets/screenshots/plugins/app-manager.png" | relative_url }})

The catalog knows each app's detect probe, install recipe, and remove command per package manager; the distro is detected from `/etc/os-release` and mapped to `apt`, `dnf`, `pacman`, or `zypper`, and an unrecognised target is refused with a message rather than a guessed command. Removals and remote installs run as deterministic scripts with a captured log. Local installs instead run through a temporary AI session on a model you pick — the plugin snapshots the package database before and after, and decides success by re-running the app's detect probe, never by trusting the agent. Root prompts surface as the masked askpass dialog in the install session's tab.

Provenance is honest: installed-with lines come from the package-database delta around the install, and vendor `curl | sh` installers (Claude Code, cursor-agent, Ollama) say plainly that they never touch the package database instead of showing an empty list. The dependency graph is queried from the package manager itself, honours autoremove semantics for removal impact, and offers a reverse lookup — which apps require this library.

Apps the catalog does not know can be added by hand: on the local host the install session identifies the software under strict official-sources-only rules, and a research session fills in a manual row's blanks (what it is, official site, detect probe, commands). A command proposed by an agent is never run as-is — it lands as a suggestion that only becomes runnable when someone clicks _Use this command_.
Installed apps on the local host also get an **Upgrade** button. It starts a temporary AI session on the model you pick that checks the project's official sources only (its own site, repository or releases page, the distribution's official repositories, or its own registry entry) for a newer release. If there is one, the session upgrades the existing install the same way it was installed; if the app is already the latest, it changes nothing. As with installs, the outcome comes from re-reading the app's version before and after ("Upgraded A → B" or "No upgrade applied"), not from what the agent reports.

| Tool                 | What it does                                                                           |
| -------------------- | -------------------------------------------------------------------------------------- |
| `app_targets`        | Lists configured targets: the local host plus any remote SSH hosts                     |
| `app_list`           | The catalog plus hand-added apps, with per-target installed state and version          |
| `app_status`         | One app on one target: installed, version, and any in-flight job's state and log       |
| `app_install`        | Starts an install and returns a job id; local installs need a thinking-capable model   |
| `app_upgrade`        | Upgrades an installed app on the local host via an AI session held to official sources |
| `app_remove`         | Starts a removal — always a deterministic scripted command                             |
| `app_deps`           | The cached dependency graph: per-app trees, reverse lookup, and removal impact         |
| `app_record_details` | Records what a hand-added app is — blanks only; commands land as suggestions           |

Other plugins can hand off to the dashboard with a deep link (`?install=python3,pip&from=graphify`) that renders a request bar naming who asked and for what — it only prefills; a human still clicks Install.

![The App Manager request bar: another plugin asked for python3, pip, and graphifyy, each with its state and an Install button]({{ "/assets/screenshots/plugins/app-manager-request.png" | relative_url }})

<details markdown="1">
<summary>Hooks, capabilities, sandbox, and remote targets</summary>

Hooks: `mcp.tool.invoke`, `http.request.before`, `http.request.authed`.

At install it asks for its own store, to run any program on the PeckBoard host, to show those programs your real home folder (`exec-real-home`, so probes find apps under `$HOME`), read access to the package databases under `/var/lib` and `/var/cache/apt` and to these folders in your home only: `~/.local/bin`, `~/.local/lib`, `~/.local/share/claude`, `~/.local/share/cursor-agent`, `~/.local/share/orca-slicer`, `~/.local/share/flatpak`, `~/.nvm` and `~/.npm-global`, SSH to any host with keys from the vault, to create, start, and read sessions, to list models, and to act as the signed-in user on its page. Its programs cannot read `~/.ssh`, `~/.aws`, `~/.config`, files directly in your home folder, or a listing of it. Running any program deserves attention at consent time: every local step is a `sh -c` script — the catalog's probes and removal recipes, plus a manual app's user-authored remove command — so a narrower program list cannot express it. SSH to any host is asked for because targets are added at run time.

The consent screen leaves both broad requests, "Run any program" and SSH to any host, unticked: until you tick "Run any program", every local check is refused, and until you tick SSH to any host, remote targets are refused. A manual app installed under your home folder outside the folders above (for example `~/.cargo/bin`) reads **Installed** without a version, because its version probe cannot read it.

Version 1.0.1 writes OrcaSlicer's `~/.local/bin/orca-slicer` wrapper with the full install path instead of `$HOME`, so Print Farm's read grant on `~/.local/share/orca-slicer` is enough to run it; a wrapper written by an earlier version keeps `$HOME` until OrcaSlicer is reinstalled. The install refuses a home folder path containing a single quote.

Local programs run in the plugin sandbox: a cleared environment, no network, no `sudo`, writes only to the caller's folder and a private temporary directory, and every program ends with its call. That has visible costs on the local host:

- A local removal runs inside its call (up to 240 seconds, during which the page waits) and usually fails at once, because `sudo` cannot work and vendor removals cannot write under `~/.local`. The job log then says to run it by hand, or to allow App Manager to run programs unsandboxed in Settings → Plugins → App Manager. Unsandboxed, removals work as before (passwordless `sudo` only).
- Steps that need Docker or `systemctl --user` fail locally, so VoiceStudio reads **Not installed** and the VoiceStudio, print-bridge, and homekit-bridge removal recipes fail.
- From a session whose folder is your home directory, `/`, or an ancestor of home, or on a system without a sandbox, local checks are refused with a message saying to run them from a project folder or the App Manager page.

Local installs and upgrades are unaffected: they run in an AI session with the agent's own tools, and remote installs and removals run over SSH on the target.

Remote targets store only `{hostname, port, username, key_id}` — a vault key reference, never a password or private key. Adding or removing a target, and adding or forgetting a manual app, are dashboard-only actions; no MCP tool can do either. The plugin was called `linux-app-manager` through 0.2.0; stored data migrates automatically.

</details>

---
title: SSH Fleet
parent: Plugins
nav_order: 25
---

# SSH Fleet

SSH Fleet keeps a registry of SSH hosts and gives sessions ten tools to act on them — run commands on one host, a tag, or the whole fleet, and read, write, or edit remote files over SFTP. A dashboard page in the sidebar shows every host with its status, credential, and tags, plus a live audit feed of every tool call: each command is attributed to the session that ran it, with a link to that session and the reason the agent was required to state. The page itself has no command box — commands come from agents, or from you in a terminal.

The same hosts power PeckBoard's interactive [terminals]({{ "/features.html#terminals" | relative_url }}): a real, tmux-persistent shell in a tab or a View pane, with credentials resolved from this plugin on every connect. The **SSH Hosts** and **SSH Activity** [dashboard widgets]({{ "/features.html#views-dashboards" | relative_url }}) read from it too.

![The SSH Fleet dashboard: a searchable host list with status dots and credentials, and the live activity feed]({{ "/assets/screenshots/plugins/ssh-fleet.png" | relative_url }})

Each host carries a hostname, port, username, a friendly label, tags, an optional pinned server-key fingerprint, and exactly one credential. The recommended credential is a reference into PeckBoard's **SSH key vault** (Settings → SSH Keys, admin-only), where named private keys are stored encrypted at rest — the plugin then holds only the key's id and core resolves the material at connect time. A host can instead carry an inline password or private key; inline hosts keep working but show a _legacy inline key_ badge in the dashboard, and their credentials sit unencrypted in the plugin's data store, so prefer the vault. The SSH client itself is built into PeckBoard core (pure-Rust russh), so credentials stay in memory and are never written to disk by a connection.

| Tool              | What it does                                                                                   |
| ----------------- | ---------------------------------------------------------------------------------------------- |
| `ssh_host_add`    | Registers a host: hostname, username, and exactly one of vault key id, password, or inline key |
| `ssh_host_update` | Updates a host by id; omitted credentials are kept, passing one switches the auth kind         |
| `ssh_host_remove` | Removes a host by id, label, or hostname                                                       |
| `ssh_host_list`   | Lists hosts with credentials redacted and last-seen status, optionally filtered by tag         |
| `ssh_probe`       | Connects and authenticates only — returns the server-key fingerprint to pin, and latency       |
| `ssh_run`         | Runs a command on one host: stdout, stderr, exit code (1 MiB per stream, up to 600 s)          |
| `ssh_run_many`    | Runs one command across a host list, a tag, or the whole fleet, with per-host results          |
| `ssh_read_file`   | Reads a remote file over SFTP as text plus base64, capped at 1 MiB                             |
| `ssh_write_file`  | Creates or overwrites a remote file over SFTP                                                  |
| `ssh_edit_file`   | Edits a remote file: full replacement or literal find/replace with an expected-count check     |

Hosts are referenced by id, label, or hostname, case-insensitively. The one setting, `connect_timeout_secs` (default 15), bounds the TCP connect and auth handshake. Up to four tool calls run at once, so a long `ssh_run` does not block the dashboard, the terminal picker, or other agents. `ssh_run_many` runs its hosts one after another and must finish within the plugin's 610-second limit: a host that could push it past that is not started and comes back `skipped: true`, so split a large fleet by tag.

<details markdown="1">
<summary>Hooks, capabilities, and upgrade notes</summary>

Hooks: `mcp.tool.invoke`, `http.request.before`, `http.request.authed`, `terminal.hosts.list`, `terminal.host.resolve`. At install it asks for its own store and settings, SSH to any host, SSH keys from the vault, and acting as the signed-in user on its page; it runs no local programs and makes no HTTP calls. SSH to any host is asked for because you register hosts at run time. The consent screen leaves it **unticked** as broad access, so until you tick it every host is refused: the agent gets `denied: …` ending in "not granted: SSH host '\*' (any host), which the plugin requested", the host's status shows the error, and the refusal appears in the activity feed and the plugin's audit log. Without the vault-key grant, inline-key and password hosts keep working and vault-key hosts are refused.

Existing inline hosts are not migrated automatically (plugins have no vault write access); re-create a host with a vault key to move it.

</details>

---
title: GitHub Bridge
parent: Plugins
nav_order: 14
---

# GitHub Bridge

GitHub Bridge syncs GitHub issues with PeckBoard kanban cards: import issues as cards, sync a card's state back to its issue, link pull requests to cards, and auto-close the GitHub issue when a card reaches a terminal step. Configure it with a GitHub token that has issue and pull-request access to the target repository.

| Tool               | What it does                                             |
| ------------------ | -------------------------------------------------------- |
| `gh_import_issues` | Imports GitHub issues into a project as kanban cards     |
| `gh_sync_card`     | Syncs a card's state back to its linked GitHub issue     |
| `gh_link_pr`       | Links a pull request to a card                           |
| `gh_status`        | Reports the bridge's connection and configuration status |

<details markdown="1">
<summary>Hooks and capabilities</summary>

Hooks: `mcp.tool.invoke`, `card.step.after` — the latter is what closes the linked issue when a card lands on a terminal step — and `http.request.authed` for the dashboard's PRs & CI feed. Document review's own [GitHub PR import]({{ "/review.html" | relative_url }}) is separate core functionality; this plugin covers the issues-to-cards direction.

At install it asks for its own store and settings, the `github_token` secret, cards (to import, update, and list them), acting as the signed-in user for the PRs & CI feed, and outbound HTTP. HTTP reaches only `api.github.com` and the origin set in `github_api_base` (for GitHub Enterprise Server, including LAN and loopback addresses), so the token cannot be sent anywhere else. If you do not grant the secret, the tools and `gh_status` report that the token cannot be read instead of failing. A call the grant does not cover is refused and shows in the plugin's audit log.

</details>

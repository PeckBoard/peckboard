---
title: Kaiad
parent: Plugins
nav_order: 16
---

# Kaiad

The Kaiad plugin is an MCP bridge to a [Kaiad](https://github.com/PeckBoard/kaiad-manager) control plane: services and deployments, builds, registry, agents, operators, and incidents, through the panel's hosted MCP server. The tool catalog is discovered live per credential scope, so what agents can call always matches what your credential allows.

It needs an API credential minted in the Kaiad panel with the `mcp.read` scope, plus `mcp.write` if agents should be able to deploy or mutate. Set `base_url` (the panel URL) and `api_key` (the credential, stored as a secret) in the plugin's settings form, Settings → Plugins → Kaiad Manager. Sessions cannot change them, and `config.json` is no longer read.

| Tool               | What it does                                                                    |
| ------------------ | ------------------------------------------------------------------------------- |
| `kaiad_configure`  | Changes nothing; answers that the connection is set in Settings                 |
| `kaiad_status`     | Checks the connection and reports the discovered tools                          |
| `kaiad_list_tools` | Lists what your credential's scopes allow, with schemas on request              |
| `kaiad_call`       | Invokes any control-plane tool by name, e.g. `list_services` or `trigger_build` |

<details markdown="1">
<summary>Wire behaviour and capabilities</summary>

Unlike the Nginx Proxy Manager bridge, Kaiad's MCP server is stateless — no session id, no initialized notification. Both SSE-framed and JSON-framed responses are handled, a call may run for up to 120 seconds (a build trigger, for example), and a remote tool error surfaces as a tool error.

Hooks: `mcp.tool.invoke`. At install it asks for its own settings, the `api_key` secret, and outbound HTTP to the `base_url` origin only, including LAN and loopback addresses for a self-hosted panel. Untick LAN or loopback on the consent screen if your panel is public; a call the grant does not cover is refused and shows in the plugin's audit log.

</details>

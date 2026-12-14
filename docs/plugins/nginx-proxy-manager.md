---
title: Nginx Proxy Manager
parent: Plugins
nav_order: 17
---

# Nginx Proxy Manager

This plugin connects sessions to a self-hosted [Nginx Proxy Manager](https://nginxproxymanager.com/) instance through the MCP server it ships — proxy hosts, redirections, streams, certificates, and access lists. The tool catalog is discovered live from your instance per API-key scope, so it always matches your NPM version.

![A plugin's details in Settings → Plugins, with its settings form and the access it requested]({{ "/assets/screenshots/plugins/bridge-settings.png" | relative_url }})

Configure it in the plugin's settings form, Settings → Plugins → Nginx Proxy Manager: `base_url` (the NPM admin URL, e.g. `http://192.168.1.10:81`) and `api_key`, stored as a secret. This is the only way to set them — sessions cannot, so the API key never enters a chat transcript, and `config.json` is no longer read.

| Tool             | What it does                                                            |
| ---------------- | ----------------------------------------------------------------------- |
| `npm_configure`  | Changes nothing; answers that the connection is set in Settings         |
| `npm_status`     | Checks the connection and reports the server info and discovered tools  |
| `npm_list_tools` | Lists what your key's scopes allow, with full schemas on request        |
| `npm_call`       | Invokes any NPM tool — proxy hosts, certificates, access lists, streams |

<details markdown="1">
<summary>Wire behaviour and capabilities</summary>

The bridge speaks stateful Streamable HTTP (session id plus initialized notification), handles both SSE-framed and JSON-framed responses, and re-initialises exactly once when NPM reports an expired MCP session. A call may run for up to 120 seconds, enough for slow remote operations such as certificate issuance. A remote tool error surfaces as a tool error, not as a payload to misread.

Hooks: `mcp.tool.invoke`. At install it asks for its own settings, the `api_key` secret, and outbound HTTP to the `base_url` origin only, including LAN and loopback addresses — which is what reaching a self-hosted instance requires. A call the grant does not cover is refused and shows in the plugin's audit log.

</details>

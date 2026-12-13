// Fixture for scripts/plugin-smoke/nginx-manager.json: a stateful Nginx
// Proxy Manager MCP endpoint (POST /api/mcp, Bearer API key, Mcp-Session-Id).

import { startMcp } from "./http-fixture.mjs";

export const TOKEN = "npm_smoke_key_0123456789";

export function start() {
  return startMcp({
    path: "/api/mcp",
    token: TOKEN,
    stateful: true,
    serverName: "npm-fixture",
    tools: [
      {
        name: "npm_list_proxy_hosts",
        description: "List proxy hosts",
        inputSchema: { type: "object", properties: {} },
        annotations: { readOnlyHint: true },
      },
      {
        name: "npm_delete_proxy_host",
        description: "Delete a proxy host",
        inputSchema: { type: "object", properties: { id: { type: "number" } } },
        annotations: { destructiveHint: true },
      },
    ],
    call: (name) =>
      name === "npm_list_proxy_hosts"
        ? [{ id: 1, domain_names: ["smoke.example.com"], forward_port: 8080 }]
        : undefined,
  });
}

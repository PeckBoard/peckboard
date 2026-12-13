// Fixture for scripts/plugin-smoke/kaiad-manager.json: Kaiad's hosted MCP
// endpoint in stateless mode (POST /mcp, Bearer `kop_` credential, no
// Mcp-Session-Id).

import { startMcp } from "./http-fixture.mjs";

export const TOKEN = "kop_smoke_token_0123456789";

export function start() {
  return startMcp({
    path: "/mcp",
    token: TOKEN,
    stateful: false,
    serverName: "kaiad-fixture",
    tools: [
      {
        name: "list_services",
        description: "List services",
        inputSchema: { type: "object", properties: {} },
        annotations: { readOnlyHint: true },
      },
    ],
    call: (name) =>
      name === "list_services"
        ? [{ id: "svc-1", name: "api", status: "running" }]
        : undefined,
  });
}

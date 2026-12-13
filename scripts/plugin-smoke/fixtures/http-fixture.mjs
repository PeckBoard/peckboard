// Shared plumbing for plugin-smoke fixture servers: a loopback HTTP server
// that records every request ({method, path, query, headers, body}) and
// answers through a handler. Node 20+, no dependencies.

import http from "node:http";

/**
 * Start a fixture on 127.0.0.1 (random port). `handle(req)` gets the
 * recorded request and returns {status, headers?, body?} (body: string or
 * JSON value). Resolves to {url, requests, close()}.
 */
export async function startFixture(handle) {
  const requests = [];
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const url = new URL(req.url, "http://fixture");
      const raw = Buffer.concat(chunks).toString("utf8");
      let body = raw;
      try {
        body = raw ? JSON.parse(raw) : null;
      } catch {}
      const entry = {
        method: req.method,
        path: url.pathname,
        query: url.search.replace(/^\?/, ""),
        headers: req.headers,
        body,
      };
      requests.push(entry);
      let out;
      try {
        out = handle(entry);
      } catch (e) {
        out = { status: 500, body: { error: String(e?.message ?? e) } };
      }
      const headers = { ...(out.headers ?? {}) };
      let payload = out.body ?? "";
      if (typeof payload !== "string") {
        payload = JSON.stringify(payload);
        headers["content-type"] ??= "application/json";
      }
      res.writeHead(out.status ?? 200, headers);
      res.end(payload);
    });
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  return {
    url: `http://127.0.0.1:${server.address().port}`,
    requests,
    close: () =>
      new Promise((resolve) => {
        server.closeAllConnections?.();
        server.close(() => resolve());
      }),
  };
}

/**
 * A Streamable HTTP MCP server on `path` (POST JSON-RPC, DELETE ends the
 * session). `token` is the Bearer it accepts (401 otherwise). `stateful`:
 * `initialize` issues an `Mcp-Session-Id` that every later request must
 * carry (400 "No valid session ID" otherwise), as the MCP TypeScript SDK's
 * stateful transport does; stateless servers issue none. `tools/list`
 * replies SSE-framed, the rest plain JSON, so both framings are exercised.
 */
export function startMcp({ path, token, stateful, serverName, tools, call }) {
  const sessions = new Set();
  return startFixture((req) => {
    if (req.path !== path) return { status: 404, body: { error: "not found" } };
    if (req.headers.authorization !== `Bearer ${token}`) {
      return { status: 401, body: { error: "unauthorized" } };
    }
    const sid = req.headers["mcp-session-id"];
    if (req.method === "DELETE") {
      sessions.delete(sid);
      return { status: 200, body: "" };
    }
    if (req.method !== "POST") return { status: 405, body: "" };
    const msg = req.body ?? {};
    const reply = (result) => ({
      status: 200,
      body: { jsonrpc: "2.0", id: msg.id, result },
    });
    if (msg.method === "initialize") {
      const headers = {};
      if (stateful) {
        const id = `sess-${sessions.size + 1}`;
        sessions.add(id);
        headers["mcp-session-id"] = id;
      }
      return {
        ...reply({
          protocolVersion: msg.params?.protocolVersion ?? "2025-03-26",
          capabilities: { tools: {} },
          serverInfo: { name: serverName, version: "1.0.0-fixture" },
          instructions: `${serverName} fixture for the Peckboard plugin smoke test.`,
        }),
        headers,
      };
    }
    if (stateful && !sessions.has(sid)) {
      return {
        status: 400,
        body: {
          jsonrpc: "2.0",
          error: {
            code: -32000,
            message: "Bad Request: No valid session ID provided",
          },
          id: null,
        },
      };
    }
    if (msg.method === "notifications/initialized") {
      return { status: 202, body: "" };
    }
    if (msg.method === "tools/list") {
      const data = JSON.stringify({
        jsonrpc: "2.0",
        id: msg.id,
        result: { tools },
      });
      return {
        status: 200,
        headers: { "content-type": "text/event-stream" },
        body: `event: message\ndata: ${data}\n\n`,
      };
    }
    if (msg.method === "tools/call") {
      const out = call(msg.params?.name, msg.params?.arguments ?? {});
      return reply(
        out === undefined
          ? {
              isError: true,
              content: [
                { type: "text", text: `unknown tool ${msg.params?.name}` },
              ],
            }
          : { content: [{ type: "text", text: JSON.stringify(out) }] },
      );
    }
    return {
      status: 200,
      body: {
        jsonrpc: "2.0",
        id: msg.id,
        error: { code: -32601, message: "method not found" },
      },
    };
  });
}

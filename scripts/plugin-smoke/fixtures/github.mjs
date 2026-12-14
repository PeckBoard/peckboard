// Fixture for scripts/plugin-smoke/github-bridge.json: a tiny GitHub REST API
// for repository `smoke/repo` with Bearer `ghp_smoke_token`: issue #1 (open)
// and pull request #2 in the issues list, the issue itself, comments, close
// (PATCH), `/rate_limit`, and pull request #5 with one green check run.
//
// github-bridge requests `lan` but not `loopback` (manifest review, finding
// 7), and a grant cannot exceed the request. So the plugin reaches this API
// on a LAN address of this machine: `${FIXTURE}` is a TCP relay on the first
// private IPv4 address (10/8, 172.16/12, 192.168/16, then 100.64/10) to the
// loopback server, and `${FIXTURE_LOOPBACK}` is the loopback server itself,
// which the shipped grant must refuse.

import net from "node:net";
import os from "node:os";
import { startFixture } from "./http-fixture.mjs";

const TOKEN = "Bearer ghp_smoke_token";
const REPO = "/repos/smoke/repo";

const ISSUE = {
  number: 1,
  title: "Smoke issue",
  body: "Imported by the plugin smoke.",
  state: "open",
  html_url: "https://github.com/smoke/repo/issues/1",
};

const PRIVATE_V4 = [/^10\./, /^172\.(1[6-9]|2\d|3[01])\./, /^192\.168\./];
const SHARED_V4 = /^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./;

function lanAddress() {
  const v4 = Object.values(os.networkInterfaces())
    .flat()
    .filter((a) => a && a.family === "IPv4" && !a.internal)
    .map((a) => a.address);
  const pick =
    v4.find((a) => PRIVATE_V4.some((re) => re.test(a))) ??
    v4.find((a) => SHARED_V4.test(a));
  if (!pick) {
    throw new Error(
      "no private IPv4 address on this machine: the github-bridge smoke reaches its fixture over lan (the plugin does not request loopback)",
    );
  }
  return pick;
}

/** Relay TCP connections on `host` (random port) to 127.0.0.1:`port`. */
async function relay(host, port) {
  const sockets = new Set();
  const server = net.createServer((client) => {
    const upstream = net.connect(port, "127.0.0.1");
    for (const s of [client, upstream]) {
      sockets.add(s);
      s.on("close", () => sockets.delete(s));
      s.on("error", () => {
        client.destroy();
        upstream.destroy();
      });
    }
    client.pipe(upstream);
    upstream.pipe(client);
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, host, resolve);
  });
  return {
    port: server.address().port,
    close: () =>
      new Promise((resolve) => {
        for (const s of sockets) s.destroy();
        server.close(() => resolve());
      }),
  };
}

export async function start() {
  const api = await serveApi();
  const host = lanAddress();
  const lan = await relay(host, new URL(api.url).port);
  return {
    url: `http://${host}:${lan.port}`,
    requests: api.requests,
    vars: { FIXTURE_LOOPBACK: api.url },
    close: async () => {
      await lan.close();
      await api.close();
    },
  };
}

function serveApi() {
  let issueState = "open";
  return startFixture((req) => {
    if (req.headers.authorization !== TOKEN) {
      return { status: 401, body: { message: "Bad credentials" } };
    }
    const m = `${req.method} ${req.path}`;
    if (m === "GET /rate_limit") {
      return {
        body: { rate: { limit: 5000, remaining: 4999, reset: 1700000000 } },
      };
    }
    if (m === `GET ${REPO}/issues`) {
      return {
        body: [
          { ...ISSUE, state: issueState },
          {
            number: 2,
            title: "A pull request",
            body: null,
            state: "open",
            html_url: "https://github.com/smoke/repo/pull/2",
            pull_request: {},
          },
        ],
      };
    }
    if (m === `GET ${REPO}/issues/1`)
      return { body: { ...ISSUE, state: issueState } };
    if (m === `POST ${REPO}/issues/1/comments`) {
      return { status: 201, body: { id: 100, body: req.body?.body ?? "" } };
    }
    if (m === `PATCH ${REPO}/issues/1`) {
      issueState = req.body?.state ?? issueState;
      return { body: { ...ISSUE, state: issueState } };
    }
    if (m === `GET ${REPO}/pulls/5`) {
      return {
        body: {
          number: 5,
          title: "Smoke PR",
          state: "open",
          draft: false,
          html_url: "https://github.com/smoke/repo/pull/5",
          head: { sha: "abc123" },
          user: { login: "smoke-dev" },
          updated_at: "2026-12-13T00:00:00Z",
          requested_reviewers: [],
          requested_teams: [],
        },
      };
    }
    if (m === `GET ${REPO}/commits/abc123/check-runs`) {
      return {
        body: { check_runs: [{ status: "completed", conclusion: "success" }] },
      };
    }
    if (m === `GET ${REPO}/commits/abc123/status`)
      return { body: { statuses: [] } };
    if (m === `GET ${REPO}/pulls/5/reviews`) {
      return { body: [{ state: "APPROVED", user: { login: "reviewer" } }] };
    }
    return { status: 404, body: { message: "Not Found" } };
  });
}

// Fixture for scripts/plugin-smoke/github-bridge.json: a tiny GitHub REST API
// for repository `smoke/repo` with Bearer `ghp_smoke_token`: issue #1 (open)
// and pull request #2 in the issues list, the issue itself, comments, close
// (PATCH), `/rate_limit`, and pull request #5 with one green check run.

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

export function start() {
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

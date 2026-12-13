// Fixture for scripts/plugin-smoke/release-testing.json: a real git
// repository the plugin's sandboxed `git` (and the `node` repository walk)
// can read, with history the New Run form needs. Not an HTTP server: the
// plugin talks to no remote service, so `url` (${FIXTURE} in the scenario)
// is the repository's absolute path; the scenario registers it as a second
// Peckboard folder. `requests` stays empty.
//
// History (fixed author, committer and dates, so the shas are stable):
//   main:    A "base: add refund" -> B "main: tidy"
//   feature: B -> C "feature: refund twice is refused"
//
// The directory lives under `.scratch/plugin-smoke/` (git-ignored, inside the
// home directory, which the plugin reads through `exec-home-read`) and is
// removed by close().

import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
  "..",
  "..",
);

export async function start() {
  const dir = path.join(
    REPO_ROOT,
    ".scratch",
    "plugin-smoke",
    `release-testing-repo-${process.pid}-${randomBytes(3).toString("hex")}`,
  );
  const repo = path.join(dir, "repo");
  fs.mkdirSync(repo, { recursive: true });
  let n = 0;
  const git = (...args) => {
    n += 1;
    const date = `2026-12-01T10:0${n % 10}:00Z`;
    return execFileSync("git", args, {
      cwd: repo,
      encoding: "utf8",
      env: {
        PATH: process.env.PATH,
        HOME: dir,
        GIT_CONFIG_NOSYSTEM: "1",
        GIT_CONFIG_GLOBAL: "/dev/null",
        GIT_AUTHOR_NAME: "Smoke",
        GIT_AUTHOR_EMAIL: "smoke@example.invalid",
        GIT_COMMITTER_NAME: "Smoke",
        GIT_COMMITTER_EMAIL: "smoke@example.invalid",
        GIT_AUTHOR_DATE: date,
        GIT_COMMITTER_DATE: date,
      },
    });
  };
  const write = (file, text) => {
    fs.mkdirSync(path.dirname(path.join(repo, file)), { recursive: true });
    fs.writeFileSync(path.join(repo, file), text);
  };
  git("init", "-q", "-b", "main");
  write(
    "src/orders.js",
    "export function refund(order) {\n  return order.total;\n}\n",
  );
  git("add", "-A");
  git("commit", "-q", "-m", "base: add refund");
  write("README.md", "# Shop\n");
  git("add", "-A");
  git("commit", "-q", "-m", "main: tidy");
  git("checkout", "-q", "-b", "feature");
  write(
    "src/orders.js",
    "export function refund(order) {\n  if (order.refunded) throw new Error('refunded');\n  return order.total;\n}\n",
  );
  git("add", "-A");
  git("commit", "-q", "-m", "feature: refund twice is refused");
  git("checkout", "-q", "main");
  return {
    url: repo,
    requests: [],
    close: async () => fs.rmSync(dir, { recursive: true, force: true }),
  };
}

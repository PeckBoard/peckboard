// Fixture for scripts/plugin-smoke/release-testing.json: a real git
// repository the plugin's sandboxed `git` (and the `find` repository walk)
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
// home directory, which the plugin reads through its `paths` read grant `~`)
// and is removed by close().
//
// Vars (B8): REPO_TILDE, the fixture's directory written as `~/…` (an
// operator's narrower path grant); OUTSIDE_REPO, a second repository in the
// system temp directory, outside the home directory and so outside the
// grant (the plugin's `cwd` there is refused).

import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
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
  const git = (...args) => gitIn(repo, ...args);
  const gitIn = (cwd, ...args) => {
    n += 1;
    const date = `2026-12-01T10:0${n % 10}:00Z`;
    return execFileSync("git", args, {
      cwd,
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

  const home = os.homedir();
  const rel = path.relative(home, dir);
  if (rel.startsWith("..") || path.isAbsolute(rel)) {
    throw new Error(
      `fixture dir ${dir} is not under the home directory ${home}`,
    );
  }
  const tmpBase = os.tmpdir().startsWith(home + path.sep)
    ? "/tmp"
    : os.tmpdir();
  const outsideDir = fs.mkdtempSync(path.join(tmpBase, "rt-outside-"));
  const outside = path.join(outsideDir, "repo");
  fs.mkdirSync(outside);
  gitIn(outside, "init", "-q", "-b", "main");
  gitIn(outside, "commit", "-q", "--allow-empty", "-m", "outside");
  return {
    url: repo,
    requests: [],
    vars: { REPO_TILDE: `~/${rel}`, OUTSIDE_REPO: outside },
    close: async () => {
      fs.rmSync(dir, { recursive: true, force: true });
      fs.rmSync(outsideDir, { recursive: true, force: true });
    },
  };
}

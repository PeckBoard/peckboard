// Smoke fixture for app-manager: the throwaway sshd of `sshd.mjs` (remote
// target) plus a scratch home directory that proves `exec-real-home` +
// `paths` instead of `exec-home-read` (B8).
//
// The server inherits the harness's environment and the fixture starts
// first, so `start()` points HOME at the scratch home and puts its
// `~/.local/bin` first on PATH (as a real server's PATH usually has it). The
// scratch home holds:
//   - `~/.local/bin/orca-slicer` (a wrapper in the 1.0.1 format) and
//     `~/.local/share/orca-slicer/VERSION`: the catalog's own OrcaSlicer probe
//     reads them through the granted prefixes;
//   - `~/.local/bin/homeprobe`: a hand-added app's binary whose `--version`
//     reports HOME and what it could read: the granted OrcaSlicer VERSION, and
//     `~/.ssh/id_smoke`, `~/.aws/credentials`, `~/.config/gh/hosts.yml`,
//     `~/notes.txt` and a listing of the home directory, none of which is
//     granted (each prints DENIED when unreadable);
//   - those secret files.
// `close()` restores HOME / PATH, stops the sshd and removes the directory.
//
// Vars: everything `sshd.mjs` returns, plus AM_HOME (the scratch home) and
// AM_ROOT (its parent: a folder that contains the server's HOME, which core
// refuses to run programs in; a fixed path such as /home is not portable).

import fs from "node:fs";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { fileURLToPath } from "node:url";
import { start as startSshd } from "./sshd.mjs";

const REPO = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "../../..",
);

const HOMEPROBE = `#!/bin/sh
r() { if v=$(cat "$1" 2>/dev/null); then printf '%s' "$v"; else printf DENIED; fi; }
[ "$1" = --version ] || exit 1
if ls "$HOME" >/dev/null 2>&1; then listing=LISTED; else listing=DENIED; fi
printf 'homeprobe home=%s granted=%s ssh=%s aws=%s gh=%s notes=%s listing=%s\\n' \\
  "$HOME" \\
  "$(r "$HOME/.local/share/orca-slicer/VERSION")" \\
  "$(r "$HOME/.ssh/id_smoke")" \\
  "$(r "$HOME/.aws/credentials")" \\
  "$(r "$HOME/.config/gh/hosts.yml")" \\
  "$(r "$HOME/notes.txt")" \\
  "$listing"
`;

function write(file, text, mode = 0o644) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text, { mode });
}

export async function start() {
  const sshd = await startSshd();
  const root = path.join(
    REPO,
    ".scratch",
    "plugin-smoke-fixtures",
    `app-manager-${Date.now()}-${randomBytes(3).toString("hex")}`,
  );
  const home = path.join(root, "home");
  const orca = path.join(home, ".local", "share", "orca-slicer");
  write(path.join(orca, "VERSION"), "2.3.1-smoke\n");
  write(
    path.join(home, ".local", "bin", "orca-slicer"),
    `#!/bin/sh\nD='${orca}'\nexport LD_LIBRARY_PATH="$D/extra-lib\${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"\nexec "$D/AppRun" "$@"\n`,
    0o755,
  );
  write(path.join(home, ".local", "bin", "homeprobe"), HOMEPROBE, 0o755);
  write(path.join(home, ".ssh", "id_smoke"), "SSH-SECRET\n", 0o600);
  write(path.join(home, ".aws", "credentials"), "AWS-SECRET\n", 0o600);
  write(path.join(home, ".config", "gh", "hosts.yml"), "GH-SECRET\n", 0o600);
  write(path.join(home, "notes.txt"), "HOME-FILE\n");

  const previous = { HOME: process.env.HOME, PATH: process.env.PATH };
  process.env.HOME = home;
  process.env.PATH = `${path.join(home, ".local", "bin")}:${process.env.PATH ?? "/usr/bin:/bin"}`;

  return {
    url: sshd.url,
    requests: sshd.requests,
    vars: { ...sshd.vars, AM_HOME: home, AM_ROOT: root },
    close: async () => {
      for (const [k, v] of Object.entries(previous)) {
        if (v === undefined) delete process.env[k];
        else process.env[k] = v;
      }
      await sshd.close();
      fs.rmSync(root, { recursive: true, force: true });
    },
  };
}

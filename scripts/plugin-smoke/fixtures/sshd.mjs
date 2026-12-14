// Smoke fixture: a throwaway OpenSSH `sshd` on an ephemeral loopback port,
// the same shape as the server's `plugin::ssh::test_support::LocalSshd`:
// fresh ed25519 host and client keys, config and log in a private directory
// under `.scratch/plugin-smoke/`, key authentication for the current user
// only, SFTP when `sftp-server` exists.
//
// `start()` → {url, requests, vars, close()}. `vars`: SSHD_HOST, SSHD_PORT,
// SSHD_USER, SSHD_KEY (OpenSSH private key text), SSHD_DIR (a directory the
// daemon's user can write, for file round trips). `close()` kills the
// daemon and every process whose command line names this fixture's config
// file (sshd's per-connection children `setsid()` and outlive the
// listener), then removes the directory. Nothing is left running:
// `pgrep -af 'sshd -D -f'` prints nothing for it afterwards.

import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "../../..",
);

function firstExisting(cands) {
  return cands.find((p) => fs.existsSync(p)) ?? null;
}

function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.once("error", reject);
    s.listen(0, "127.0.0.1", () => {
      const { port } = s.address();
      s.close(() => resolve(port));
    });
  });
}

function canConnect(port) {
  return new Promise((resolve) => {
    const c = net.connect({ host: "127.0.0.1", port });
    c.once("connect", () => {
      c.destroy();
      resolve(true);
    });
    c.once("error", () => resolve(false));
  });
}

/** SIGKILL every process whose argv contains `needle` (Linux /proc). */
function killByArg(needle) {
  let procs = [];
  try {
    procs = fs.readdirSync("/proc");
  } catch {
    return;
  }
  for (const p of procs) {
    if (!/^\d+$/.test(p)) continue;
    let argv;
    try {
      argv = fs.readFileSync(`/proc/${p}/cmdline`).toString("utf8").split("\0");
    } catch {
      continue;
    }
    if (argv.includes(needle)) {
      try {
        process.kill(Number(p), "SIGKILL");
      } catch {}
    }
  }
}

export async function start() {
  const sshd = firstExisting(["/usr/sbin/sshd", "/usr/bin/sshd", "/sbin/sshd"]);
  const keygen = firstExisting(["/usr/bin/ssh-keygen", "/bin/ssh-keygen"]);
  if (!sshd || !keygen) throw new Error("sshd / ssh-keygen not installed");
  const sftp = firstExisting([
    "/usr/lib/openssh/sftp-server",
    "/usr/libexec/openssh/sftp-server",
    "/usr/libexec/sftp-server",
    "/usr/lib/ssh/sftp-server",
  ]);
  const user =
    process.env.USER || process.env.LOGNAME || os.userInfo().username;

  const base = path.join(REPO, ".scratch", "plugin-smoke");
  fs.mkdirSync(base, { recursive: true });
  const dir = fs.mkdtempSync(path.join(base, "sshd-"));
  const hostKey = path.join(dir, "hostkey");
  const clientKey = path.join(dir, "id");
  const authKeys = path.join(dir, "authorized_keys");
  const config = path.join(dir, "sshd_config");
  const logFile = path.join(dir, "sshd.log");
  const files = path.join(dir, "files");
  fs.mkdirSync(files);
  for (const k of [hostKey, clientKey]) {
    const r = spawnSync(keygen, ["-t", "ed25519", "-N", "", "-q", "-f", k]);
    if (r.status !== 0) throw new Error(`ssh-keygen failed: ${r.stderr}`);
  }
  fs.copyFileSync(`${clientKey}.pub`, authKeys);
  const port = await freePort();
  let cfg =
    `Port ${port}\nListenAddress 127.0.0.1\nHostKey ${hostKey}\n` +
    `AuthorizedKeysFile ${authKeys}\nStrictModes no\nUsePAM no\n` +
    `PasswordAuthentication no\nKbdInteractiveAuthentication no\n` +
    `PubkeyAuthentication yes\nLogLevel ERROR\nLoginGraceTime 10\n` +
    `PidFile ${path.join(dir, "sshd.pid")}\n`;
  if (sftp) cfg += `Subsystem sftp ${sftp}\n`;
  fs.writeFileSync(config, cfg);

  const child = spawn(sshd, ["-D", "-f", config, "-E", logFile], {
    stdio: "ignore",
    detached: true,
  });
  child.unref();

  const close = async () => {
    try {
      process.kill(-child.pid, "SIGKILL");
    } catch {}
    killByArg(config);
    fs.rmSync(dir, { recursive: true, force: true });
  };

  let up = false;
  for (let i = 0; i < 50 && !up; i++) {
    up = await canConnect(port);
    if (!up) await new Promise((r) => setTimeout(r, 100));
  }
  if (!up) {
    const log = fs.existsSync(logFile) ? fs.readFileSync(logFile, "utf8") : "";
    await close();
    throw new Error(`sshd never accepted on ${port}: ${log}`);
  }
  return {
    url: `ssh://127.0.0.1:${port}`,
    requests: [],
    vars: {
      SSHD_HOST: "127.0.0.1",
      SSHD_PORT: port,
      SSHD_USER: user,
      SSHD_KEY: fs.readFileSync(clientKey, "utf8"),
      SSHD_DIR: files,
      SSHD_SFTP: sftp ? "yes" : "no",
    },
    close,
  };
}

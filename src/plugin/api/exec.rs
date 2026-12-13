//! Running programs (`exec`, `exec_any`) and the shared [`prepare_exec`].

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;

use super::context::InvocationContext;
use super::error_json;
use super::files::caller_folder_root;
use crate::db::Db;

// ── Allowlisted process execution (gated, scoped to the caller's folder) ──
//
// `peckboard_exec` runs a build/VCS/test command for a plugin tool (git, the
// project's test runner, …). The boundaries the WASM sandbox can't enforce
// live here: the executable must be a bare name on a fixed allowlist (no path,
// no shell — args are passed as an argv array, never interpolated), the cwd is
// pinned to the caller's project folder, output is byte-capped, and the child
// is killed past a timeout.

const EXEC_MAX_OUTPUT_BYTES: usize = 1024 * 1024; // 1 MiB per stream
const EXEC_DEFAULT_TIMEOUT_SECS: u64 = 120;
const EXEC_MAX_TIMEOUT_SECS: u64 = 600;
/// How long a finished command's pipes may stay open (held by a process it
/// backgrounded) before exec returns without them.
const EXEC_DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Scratch working directory (under the data dir) for a folder-less
/// full-authority exec. Never the data dir itself — that is where
/// `ssh_vault_key` / `jwt_secret` / `peckboard.db` live.
pub(in crate::plugin) const PLUGIN_EXEC_DIR: &str = "plugin-exec";

/// Executables a plugin may run. Bare names only — resolved via `PATH` by the
/// OS. Kept to version control, package managers, build drivers, and test
/// runners; nothing that reads arbitrary shell input.
const EXEC_ALLOWLIST: &[&str] = &[
    "git", "cargo", "rustc", "npm", "npx", "node", "pnpm", "yarn", "deno", "bun", "python",
    "python3", "pytest", "tox", "go", "make", "just", "bazel", "gradle", "mvn", "dotnet",
    "phpunit", "composer", "bundle", "rake", "rspec", "ruby", "jest", "vitest", "mocha", "tsc",
    "eslint", "prettier", "ruff", "mypy", "flake8", "ctest", "cmake", "ant", "swift", "dart",
    "flutter",
];

#[derive(Deserialize)]
struct ExecRequest {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

/// Output drained so far from one child pipe.
#[derive(Default)]
struct Drained {
    bytes: Vec<u8>,
    truncated: bool,
}

/// Drain a child pipe into a byte-capped buffer on its own thread. Reading to
/// EOF (even past the cap, discarding the overflow) keeps the child from
/// blocking on a full pipe. The buffer is shared so the caller can snapshot
/// it without waiting for EOF: a process the command backgrounded may hold
/// the pipe open long after the command itself exited (the thread then lives
/// on until that process closes it, and its later output is discarded).
fn drain_capped<R: std::io::Read + Send + 'static>(
    mut r: R,
) -> (Arc<Mutex<Drained>>, std::thread::JoinHandle<()>) {
    let shared = Arc::new(Mutex::new(Drained::default()));
    let sink = shared.clone();
    let handle = std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut d = sink.lock().unwrap_or_else(|p| p.into_inner());
                    if d.bytes.len() < EXEC_MAX_OUTPUT_BYTES {
                        let room = EXEC_MAX_OUTPUT_BYTES - d.bytes.len();
                        if n > room {
                            d.bytes.extend_from_slice(&buf[..room]);
                            d.truncated = true;
                        } else {
                            d.bytes.extend_from_slice(&buf[..n]);
                        }
                    } else {
                        d.truncated = true;
                    }
                }
                Err(_) => break,
            }
        }
    });
    (shared, handle)
}

/// Snapshot a drained pipe: `(bytes, truncated)`.
fn drained(d: &Arc<Mutex<Drained>>) -> (Vec<u8>, bool) {
    let d = d.lock().unwrap_or_else(|p| p.into_inner());
    (d.bytes.clone(), d.truncated)
}

/// Proof token: bearer has validated a program name and resolved its cwd/env
/// through [`prepare_exec`] (bare executable name, caller-folder cwd, custom
/// env + output masker). Fields are private so the only way to obtain one is
/// that function — `crate::background::BackgroundRegistry::spawn` takes it by
/// value, so a background task can never run an unvalidated program or cwd.
/// See `handle_run_background` for an example.
pub(crate) struct PreparedExec {
    program: String,
    cwd: PathBuf,
    env: Vec<(String, String)>,
    masker: crate::service::secret_mask::SecretMasker,
    /// Names of visible encrypted vars left unset (locked). Never values.
    locked_secrets: Vec<String>,
}

impl PreparedExec {
    /// `(program, cwd, env, masker)`.
    pub(crate) fn into_parts(
        self,
    ) -> (
        String,
        PathBuf,
        Vec<(String, String)>,
        crate::service::secret_mask::SecretMasker,
    ) {
        (self.program, self.cwd, self.env, self.masker)
    }

    /// The agent-facing note naming visible secrets left unset because they
    /// are locked (names only), or `None` when every one resolved.
    pub(crate) fn locked_secrets_notice(&self) -> Option<String> {
        crate::service::secret_mask::locked_secrets_notice(&self.locked_secrets)
    }
}

/// Validate `command` and resolve the cwd/env for running it on behalf of
/// `inv`. Blocking (DB reads) — call from a blocking thread only.
///
/// `enforce_allowlist` / `authority_root`: see [`exec_impl`].
pub(crate) fn prepare_exec(
    db: &Db,
    command: &str,
    inv: &InvocationContext,
    enforce_allowlist: bool,
    authority_root: Option<&std::path::Path>,
) -> Result<PreparedExec, String> {
    if command.is_empty() {
        return Err("command is required".into());
    }
    // Bare executable name only — no path component, no shell metacharacters.
    // This holds even for the unrestricted variant: args are an argv array, so
    // there is never a shell to interpret metacharacters, and the program is
    // resolved by name via PATH inside the folder-pinned cwd.
    if command.contains('/')
        || command.contains('\\')
        || command.contains(|c: char| c.is_whitespace())
    {
        return Err("command must be a bare executable name".into());
    }
    if enforce_allowlist && !EXEC_ALLOWLIST.contains(&command) {
        return Err(format!(
            "command '{command}' is not on the allowlist; permitted: {}",
            EXEC_ALLOWLIST.join(", ")
        ));
    }
    // Privilege escalation can never work inside the agent sandbox (the
    // Landlock domain sets no_new_privs), so say so instead of letting sudo
    // fail with a confusing "no new privileges" / askpass error.
    if crate::sandbox::status().enforced
        && matches!(command, "sudo" | "su" | "doas" | "pkexec" | "run0")
    {
        return Err(format!(
            "'{command}' is unavailable: agent commands run inside Peckboard's agent sandbox, \
             which forbids privilege escalation. Ask the user to run the root step \
             themselves."
        ));
    }
    let authority_fallback = authority_root
        .filter(|_| inv.authority && inv.folder_id.is_none())
        .map(|p| p.join(PLUGIN_EXEC_DIR));
    let cwd = match caller_folder_root(db, inv) {
        Ok(r) => r,
        // The exec cwd is a working directory, not a jail (unlike the
        // fs_jail-backed file functions): what bounds this call is the
        // permission grant plus the bare-name check, both already applied.
        // It is still deliberately a scratch dir rather than the data dir —
        // see `authority_root` on `exec_impl`.
        Err(_) if authority_fallback.is_some() => {
            let dir = authority_fallback.unwrap();
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("failed to prepare the exec working directory: {e}"))?;
            dir
        }
        Err(e) => return Err(e),
    };

    // Commands run WITH the custom env vars (Settings → Environment
    // Variables) visible to this folder — globals plus the folder's own,
    // folder winning on a name collision; plain always, encrypted while ANY
    // user's unlock cache is warm (a deliberate DB-wide sharing decision —
    // see the doc comment on `command_env_blocking`) — layered over the
    // inherited host env (custom wins on collision: user-configured beats
    // ambient). The agent itself never gets these values: its own process
    // env carries no custom vars, and any secret a command prints is masked
    // with the returned masker before the agent can read it.
    let (mut env, mut masker, mut locked) =
        crate::service::secret_mask::command_env_blocking(db, inv.folder_id.as_deref());
    // A secret this command can see is locked: on an interactive session ask
    // its owner now (the same prompt dispatch raises) instead of silently
    // running without it, then rebuild the env from the refreshed cache.
    if !locked.is_empty() && unlock_prompt_allowed(db, inv) {
        let session_id = inv.session_id.as_deref().unwrap_or_default();
        let mut by_owner: std::collections::BTreeMap<String, (Vec<String>, Vec<String>)> =
            std::collections::BTreeMap::new();
        for v in &locked {
            if let Some(owner) = &v.owner {
                let (names, ids) = by_owner.entry(owner.clone()).or_default();
                names.push(v.name.clone());
                ids.push(v.id.clone());
            }
        }
        let mut unlocked_any = false;
        for (owner, (names, ids)) in by_owner {
            unlocked_any |= crate::service::env_vars::prompt_unlock_blocking(
                session_id,
                &owner,
                names,
                &ids,
                Duration::from_secs(EXEC_UNLOCK_WAIT_SECS),
            );
        }
        if unlocked_any {
            (env, masker, locked) =
                crate::service::secret_mask::command_env_blocking(db, inv.folder_id.as_deref());
        }
    }
    // Whatever is still locked (headless session, cancelled, timed out) runs
    // unset; its names go back to the agent as a notice.
    let mut locked_secrets: Vec<String> = locked.into_iter().map(|v| v.name).collect();
    locked_secrets.sort();
    locked_secrets.dedup();
    Ok(PreparedExec {
        program: command.to_string(),
        cwd,
        env,
        masker,
        locked_secrets,
    })
}

/// Longest a command waits on an exec-time unlock prompt. Well under the
/// agent CLI's ~60s MCP tool-call timeout, so a command that waited on the
/// prompt can still run and return inside the same tool call.
const EXEC_UNLOCK_WAIT_SECS: u64 = 30;

/// May this exec block on an unlock prompt? Only an MCP call from an
/// interactive session: workers and repeating-task sessions are headless
/// (nobody is there to answer), pre-hatchers can't run commands at all, and
/// user-authority or session-less calls have no session to prompt on.
fn unlock_prompt_allowed(db: &Db, inv: &InvocationContext) -> bool {
    if inv.authority {
        return false;
    }
    let Some(session_id) = inv.session_id.as_deref() else {
        return false;
    };
    match db.get_session_blocking(session_id) {
        Ok(Some(s)) => !s.is_worker && s.repeating_task_id.is_none(),
        _ => false,
    }
}

/// `peckboard_exec` — run an allowlisted command in the caller's project
/// folder. Input: `{"command", "args"?: [..], "timeout_secs"?}`. Output:
/// `{"exit_code", "stdout", "stderr", "stdout_truncated", "stderr_truncated",
/// "timed_out"}` or an `{"error"}` envelope.
///
/// `authority_root` is the data dir a folder-less full-**user**-authority
/// caller (a plugin's own authenticated UI page — a global `sidebar_items`
/// page has no project/session to resolve a folder from) falls back to. The
/// cwd used is [`PLUGIN_EXEC_DIR`] *underneath* it, never the data dir
/// itself: `<data_dir>` holds `ssh_vault_key`, `jwt_secret`, and
/// `peckboard.db`, and the allowlist admits general-purpose interpreters
/// (`python3`, `node`, `ruby`, …), so a cwd of `<data_dir>` would hand any
/// `process_exec` plugin the SSH key vault by relative path. `None` (the MCP
/// tool bridge, which is never full authority) keeps the refusal: the
/// per-folder floor is what keeps a tool call inside the calling session's
/// reach, and no user stands behind it to widen it.
pub(crate) fn exec_impl(
    db: &Db,
    input: &str,
    inv: &InvocationContext,
    enforce_allowlist: bool,
    authority_root: Option<&std::path::Path>,
) -> String {
    let req: ExecRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let command = req.command.trim();
    let PreparedExec {
        cwd: root,
        env: inject_env,
        masker,
        locked_secrets,
        ..
    } = match prepare_exec(db, command, inv, enforce_allowlist, authority_root) {
        Ok(p) => p,
        Err(e) => return error_json(e),
    };
    let timeout_secs = req
        .timeout_secs
        .unwrap_or(EXEC_DEFAULT_TIMEOUT_SECS)
        .clamp(1, EXEC_MAX_TIMEOUT_SECS);
    let timeout = Duration::from_secs(timeout_secs);

    use std::process::Stdio;
    // Agent sandbox: only this call's folder is writable; the data dir is
    // off limits (see `crate::sandbox`). Also resets SIGINT/SIGQUIT.
    let mut cmd =
        crate::sandbox::SandboxedCommand::new(command, &crate::sandbox::SpawnScope::folder(&root));
    cmd.args(&req.args)
        .envs(inject_env.iter().map(|(k, v)| (k, v)))
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Own process group, so a timeout takes down the whole tree (a `bash -c`
    // loop's `sleep` too), not just the leader.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut *cmd, 0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return error_json(format!("failed to start '{command}': {e}")),
    };

    let stdout_h = child.stdout.take().map(drain_capped);
    let stderr_h = child.stderr.take().map(drain_capped);

    // Poll for exit, killing the child if it overruns the timeout.
    let start = std::time::Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    // Group first, while the unreaped leader still pins the
                    // pgid (no reuse risk), then the leader itself.
                    #[cfg(unix)]
                    // SAFETY: plain syscall; negative pid addresses the
                    // group created by `process_group(0)` above.
                    unsafe {
                        libc::kill(-(child.id() as i32), libc::SIGKILL);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return error_json(format!("wait failed: {e}")),
        }
    };

    // The command is done, but a process it backgrounded (`x &`, `nohup x &`
    // whose redirect sits inside the backgrounded list) may still hold the
    // pipes open. Give the drains a short grace for trailing output, then
    // return what we have instead of waiting for that process to end.
    let drain_deadline = std::time::Instant::now() + EXEC_DRAIN_GRACE;
    let mut output_detached = false;
    for (_, h) in stdout_h.iter().chain(stderr_h.iter()) {
        while !h.is_finished() {
            if std::time::Instant::now() >= drain_deadline {
                output_detached = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let (stdout, stdout_truncated) = stdout_h.map(|(d, _)| drained(&d)).unwrap_or_default();
    let (stderr, stderr_truncated) = stderr_h.map(|(d, _)| drained(&d)).unwrap_or_default();

    // Console output is the one surface where an env secret could reach the
    // agent — mask known secret values (verbatim or interleaved) with `*`.
    let stdout = String::from_utf8_lossy(&stdout);
    let stderr = String::from_utf8_lossy(&stderr);
    let mut out = serde_json::json!({
        "exit_code": status.and_then(|s| s.code()),
        "stdout": masker.mask(&stdout),
        "stderr": masker.mask(&stderr),
        "stdout_truncated": stdout_truncated,
        "stderr_truncated": stderr_truncated,
        "timed_out": timed_out,
    });
    if timed_out {
        out["message"] = serde_json::json!(format!(
            "killed after the {timeout_secs}s command timeout (timeout_secs; max \
             {EXEC_MAX_TIMEOUT_SECS})"
        ));
    } else if output_detached {
        out["output_detached"] = serde_json::json!(true);
        out["message"] = serde_json::json!(
            "the command exited but a process it started in the background still holds \
             its stdout/stderr; returned without waiting for it (later output is discarded \
             \u{2014} redirect a background process's output to a file, e.g. \
             `(x > log 2>&1 &)`, or use run_background)"
        );
    }
    if let Some(note) = crate::service::secret_mask::locked_secrets_notice(&locked_secrets) {
        out["secret_env_notice"] = serde_json::json!(note);
    }
    out.to_string()
}

/// Run a JSON envelope's `stdout`/`stderr` fields through the secret masker
/// (custom env values + sensitive-named host env). Non-object or unmatched
/// output passes through unchanged. Blocking — same thread contract as
/// [`exec_impl`].
pub(in crate::plugin) fn mask_console_envelope(db: &Db, out: String) -> String {
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&out) else {
        return out;
    };
    let masker = crate::service::secret_mask::masker_blocking(db);
    crate::service::secret_mask::mask_console_fields(&mut v, &masker);
    v.to_string()
}

/// Mask every string field of a JSON tool envelope (not just `stdout`/
/// `stderr`) — for read-style host calls (e.g. `peckboard_ssh_read_file`)
/// whose secret-bearing output isn't confined to a console field.
pub(in crate::plugin) fn mask_full_envelope(db: &Db, out: String) -> String {
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&out) else {
        return out;
    };
    let masker = crate::service::secret_mask::masker_blocking(db);
    crate::service::secret_mask::mask_json_strings(&mut v, &masker);
    v.to_string()
}

//! Programs run by WebAssembly plugins (`exec`, `exec-any`) under the
//! plugin exec profile ([`crate::sandbox::plugin_exec`]), async and
//! cancellable.
//!
//! The guard has already checked the capability and, for `exec`, that the
//! program is one the grant names. What happens here:
//!
//! - a private temp directory `<data>/plugin-exec/tmp/<plugin>-<call>-<n>`
//!   (the plugin call's id plus a counter, since one plugin call may run
//!   several programs and call ids repeat across plugins) is created, set
//!   as `TMPDIR` / `TMP` / `TEMP` and removed afterwards, also when the call
//!   is cancelled;
//! - the environment is the profile's base set plus the name=value pairs
//!   of the request's `env` object (names must be declared in the
//!   manifest's `exec.env`; names on the profile's deny-list
//!   ([`profile::env_name_refused`]) are refused with an audit entry) and,
//!   only with `exec-user-env`, the user's custom variables visible to the
//!   caller's folder. Nothing is copied from the server's environment, so
//!   a declared name never receives the server's value. Output is masked
//!   for secrets either way;
//! - a caller's folder or write grant that is `/`, the home directory or an
//!   ancestor of it is refused with an audit entry unless the operator
//!   allowed the plugin to run programs unsandboxed;
//! - the program runs in its own process group under the profile (which
//!   also keeps it from leaving the group: `setsid` / `setpgid` fail); the
//!   cwd is the caller's folder, or the temp directory when the call has
//!   none;
//! - on the call's cancellation (deadline, caller gone, unload), on the
//!   request's timeout and on normal exit the whole process group is
//!   killed (`SIGKILL`), so nothing the program started outlives the call.
//!
//! The common MCP tools and background tasks keep using
//! [`super::exec::exec_impl`] (the agent sandbox); nothing here changes them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use peckboard_plugin_runtime::manifest::{Capability, Grant};
use peckboard_plugin_runtime::{AuditEvent, AuditSink, CancelToken, Outcome};
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use super::InvocationContext;
use super::error_json;
use super::files::caller_folder_root;
use crate::db::Db;
use crate::sandbox::plugin_exec::{self as profile, Confinement, ExecProfile};

const MAX_OUTPUT_BYTES: usize = 1024 * 1024; // 1 MiB per stream
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;
/// How long output readers may take after the process group is gone.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Everything one program run needs from the plugin and its call.
pub(crate) struct ExecCall {
    pub db: Db,
    pub data_dir: PathBuf,
    pub plugin_id: String,
    pub call_id: u64,
    pub grant: Arc<Grant>,
    /// The manifest's `exec.env` names.
    pub declared_env: Arc<Vec<String>>,
    /// The caller's scope, when the call has one.
    pub caller: Option<InvocationContext>,
    /// Where refusals of this module are recorded.
    pub audit: Arc<dyn AuditSink>,
    /// The hook the plugin call delivers, and the import (`exec#exec` /
    /// `exec#exec-any`) and capability being served, for audit entries.
    pub hook: String,
    pub import: String,
    pub capability: Option<String>,
}

impl ExecCall {
    /// Record a refusal (program not started) and return its error JSON.
    fn refuse(&self, reason: String) -> String {
        self.audit.record(AuditEvent {
            plugin_id: self.plugin_id.clone(),
            call_id: self.call_id,
            hook: self.hook.clone(),
            import: self.import.clone(),
            capability: self.capability.clone(),
            outcome: Outcome::Denied,
            detail: reason.clone(),
            at_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        });
        error_json(reason)
    }
}

#[derive(Deserialize)]
struct ExecRequest {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    /// Values for declared environment names.
    #[serde(default)]
    env: BTreeMap<String, String>,
}

/// The directory under the data dir holding every call's temp directory.
pub(crate) fn tmp_root(data_dir: &Path) -> PathBuf {
    data_dir.join(super::exec::PLUGIN_EXEC_DIR).join("tmp")
}

/// A call's temp directory; removed on drop unless already removed.
struct TempDir {
    path: Option<PathBuf>,
}

impl TempDir {
    fn create(data_dir: &Path, plugin_id: &str, call_id: u64) -> std::io::Result<TempDir> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = tmp_root(data_dir);
        std::fs::create_dir_all(&root)?;
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!("{plugin_id}-{call_id}-{n}"));
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&path)?;
        Ok(TempDir { path: Some(path) })
    }

    fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("temp dir present until removed")
    }

    async fn remove(mut self) {
        if let Some(p) = self.path.take() {
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(p)).await;
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let Some(p) = self.path.take() else {
            return;
        };
        // Cancelled mid-run: the process group was just killed (the guard
        // below drops first). Remove off the async workers when possible.
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn_blocking(move || {
                    if std::fs::remove_dir_all(&p).is_err() {
                        std::thread::sleep(Duration::from_millis(200));
                        let _ = std::fs::remove_dir_all(&p);
                    }
                });
            }
            Err(_) => {
                let _ = std::fs::remove_dir_all(&p);
            }
        }
    }
}

/// Kills the program's whole process group when dropped (cancellation) or
/// when [`GroupKill::kill`] is called.
struct GroupKill {
    pgid: Option<i32>,
}

impl GroupKill {
    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            // SAFETY: plain syscall; a negative pid addresses the group the
            // child leads (`process_group(0)`).
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        #[cfg(not(unix))]
        {
            self.pgid = None;
        }
    }
}

impl Drop for GroupKill {
    fn drop(&mut self) {
        self.kill();
    }
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(mut r: R) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = MAX_OUTPUT_BYTES.saturating_sub(out.len());
                if n > room {
                    out.extend_from_slice(&buf[..room]);
                    truncated = true;
                } else {
                    out.extend_from_slice(&buf[..n]);
                }
            }
        }
    }
    (out, truncated)
}

/// A reader's output: `(bytes, truncated, detached)`; detached when it did
/// not finish within [`DRAIN_GRACE`].
async fn collect(h: Option<tokio::task::JoinHandle<(Vec<u8>, bool)>>) -> (Vec<u8>, bool, bool) {
    let Some(mut h) = h else {
        return (Vec::new(), false, false);
    };
    match tokio::time::timeout(DRAIN_GRACE, &mut h).await {
        Ok(Ok((bytes, truncated))) => (bytes, truncated, false),
        Ok(Err(_)) => (Vec::new(), false, false),
        Err(_) => {
            h.abort();
            (Vec::new(), false, true)
        }
    }
}

fn valid_program_name(command: &str) -> bool {
    !command.is_empty()
        && !command.contains('/')
        && !command.contains('\\')
        && !command.contains(|c: char| c.is_whitespace())
}

/// What the blocking preparation found.
struct Prepared {
    folder: Option<PathBuf>,
    user_env: Vec<(String, String)>,
    masker: crate::service::secret_mask::SecretMasker,
    locked: Vec<String>,
}

fn prepare_blocking(
    db: &Db,
    caller: Option<&InvocationContext>,
    user_env: bool,
) -> Result<Prepared, String> {
    let folder = match caller {
        Some(inv) if inv.folder_id.is_some() => Some(caller_folder_root(db, inv)?),
        _ => None,
    };
    let folder_id = caller.and_then(|c| c.folder_id.as_deref());
    let (env, masker, locked) = crate::service::secret_mask::command_env_blocking(db, folder_id);
    let (user_env, locked) = if user_env {
        let mut names: Vec<String> = locked.into_iter().map(|v| v.name).collect();
        names.sort();
        names.dedup();
        (env, names)
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(Prepared {
        folder,
        user_env,
        masker,
        locked,
    })
}

/// Run one program for a plugin. Returns the host-call JSON: `{"exit_code",
/// "stdout", "stderr", "stdout_truncated", "stderr_truncated", "timed_out",
/// "sandbox", "not_enforced"}` or an `{"error"}` envelope. When `cancel`
/// fires the program's process group is killed and the temp directory
/// removed; dropping the returned future does the same.
pub(crate) async fn run(call: ExecCall, input: String, cancel: CancelToken) -> String {
    let req: ExecRequest = match serde_json::from_str(&input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let command = req.command.trim().to_string();
    if !valid_program_name(&command) {
        return error_json("command must be a bare executable name");
    }
    // The plugin's own name=value pairs: names on the deny-list never,
    // other names only when declared in `exec.env`.
    if let Some(reason) = req.env.keys().find_map(|k| profile::env_name_refused(k)) {
        return call.refuse(reason);
    }
    if let Some(k) = req
        .env
        .keys()
        .find(|k| !call.declared_env.iter().any(|d| d == *k))
    {
        return call.refuse(format!(
            "environment variable '{k}' is not declared in the manifest's exec.env"
        ));
    }
    let timeout = Duration::from_secs(
        req.timeout_secs
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(1, MAX_TIMEOUT_SECS),
    );
    let grant = call.grant.clone();
    let user_env = grant.has(Capability::ExecUserEnv);

    let db = call.db.clone();
    let caller = call.caller.clone();
    let prepared =
        match tokio::task::spawn_blocking(move || prepare_blocking(&db, caller.as_ref(), user_env))
            .await
        {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => return error_json(e),
            Err(e) => return error_json(format!("preparing the program failed: {e}")),
        };

    let tmp = match TempDir::create(&call.data_dir, &call.plugin_id, call.call_id) {
        Ok(t) => t,
        Err(e) => return error_json(format!("could not create the temp directory: {e}")),
    };

    // The user's custom variables (exec-user-env), then the request's own
    // values. Nothing from the server's environment.
    let mut env: Vec<(String, String)> = prepared.user_env.clone();
    env.extend(req.env.iter().map(|(k, v)| (k.clone(), v.clone())));

    let granted = peckboard_plugin_runtime::paths::resolve_grants(&grant.paths);
    let exec_profile = ExecProfile {
        data_dir: call.data_dir.clone(),
        tmp_dir: tmp.path().to_path_buf(),
        folder: prepared.folder.clone(),
        read_paths: granted
            .iter()
            .filter(|g| g.mode.can_read() && !g.mode.can_write())
            .map(|g| g.prefix.clone())
            .collect(),
        write_paths: granted
            .iter()
            .filter(|g| g.mode.can_write())
            .map(|g| g.prefix.clone())
            .collect(),
        home_read: grant.has(Capability::ExecHomeRead),
        network: grant.has(Capability::ExecNetwork),
    };
    if let Err(e) = profile::check_writable_roots(&exec_profile, grant.allow_unsandboxed) {
        tmp.remove().await;
        return call.refuse(e);
    }
    let (mut cmd, confinement) =
        match profile::command(&command, &exec_profile, &env, grant.allow_unsandboxed) {
            Ok(c) => c,
            Err(e) => {
                tmp.remove().await;
                return error_json(e);
            }
        };
    let cwd = prepared
        .folder
        .clone()
        .unwrap_or_else(|| tmp.path().to_path_buf());
    cmd.args(&req.args)
        .current_dir(&cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            tmp.remove().await;
            return error_json(format!("failed to start '{command}': {e}"));
        }
    };
    // Declared after `child`, so on drop (cancellation) the group is killed
    // while the leader is still unreaped and its pgid cannot be reused.
    let mut group = GroupKill {
        pgid: child.id().map(|p| p as i32),
    };
    let stdout = child.stdout.take().map(|s| tokio::spawn(read_capped(s)));
    let stderr = child.stderr.take().map(|s| tokio::spawn(read_capped(s)));

    let mut timed_out = false;
    let mut cancelled = false;
    let status = tokio::select! {
        biased;
        _ = cancel.as_tokio().cancelled() => { cancelled = true; None }
        s = child.wait() => s.ok(),
        _ = tokio::time::sleep(timeout) => { timed_out = true; None }
    };
    // Whatever happened, nothing the program started outlives it.
    group.kill();
    if status.is_none() {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    }
    // The group is dead, so the pipes close; a reader still busy after the
    // grace holds a pipe some escaped process inherited.
    let (out, out_trunc, out_detached) = collect(stdout).await;
    let (err, err_trunc, err_detached) = collect(stderr).await;
    let detached = out_detached || err_detached;
    tmp.remove().await;
    if cancelled {
        return error_json("cancelled: the plugin call ended; the program was killed");
    }

    let masker = &prepared.masker;
    let mut v = serde_json::json!({
        "exit_code": status.and_then(|s| s.code()),
        "stdout": masker.mask(&String::from_utf8_lossy(&out)),
        "stderr": masker.mask(&String::from_utf8_lossy(&err)),
        "stdout_truncated": out_trunc,
        "stderr_truncated": err_trunc,
        "timed_out": timed_out,
        "sandbox": confinement.as_str(),
    });
    if confinement == Confinement::Landlock {
        let not = profile::enforcement().not_enforced_for(exec_profile.network);
        v["not_enforced"] = serde_json::json!(not);
    }
    if timed_out {
        v["message"] = serde_json::json!(format!(
            "killed after the {}s command timeout (timeout_secs; max {MAX_TIMEOUT_SECS})",
            timeout.as_secs()
        ));
    } else if detached {
        v["output_detached"] = serde_json::json!(true);
    }
    if let Some(note) = crate::service::secret_mask::locked_secrets_notice(&prepared.locked) {
        v["secret_env_notice"] = serde_json::json!(note);
    }
    v.to_string()
}

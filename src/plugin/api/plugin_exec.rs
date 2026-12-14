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
//!   cwd is the request's `cwd` (inside a granted path, checked by the guard
//!   and again here; `/`, the home directory and its ancestors refused),
//!   else the Peckboard folder named by `folder_id` (capability
//!   `exec-folders`; added to the read set, not writable; same refusals;
//!   only a folder the call's user or calling session's owner may access,
//!   and never on a call without a caller: `check_folder_caller`),
//!   else the caller's folder, else the temp directory;
//! - the network is open only with `exec-network` and, when the manifest
//!   lists `exec.network_programs`, only for the listed programs the grant
//!   keeps; every other program gets the network-denying profile;
//! - the request's in-memory `files` (name → text or `{"base64"}`, at most
//!   16 of 64 KiB) are written to `<temp>/files/<name>` (0600) and every
//!   `{{file:NAME}}` in `args` becomes that path, so a secret never sits in
//!   argv (`/proc/<pid>/cmdline`) or the environment; they go with the temp
//!   directory;
//! - `HOME` is the real home directory with `exec-home-read` or
//!   `exec-real-home` (the latter without widening reads); the reply's
//!   `not_granted` names `exec-*` refinements the operator left out;
//! - on the call's cancellation (deadline, caller gone, unload), on the
//!   request's timeout and on normal exit the whole process group is
//!   killed (`SIGKILL`), so nothing the program started outlives the call.
//!
//! The common MCP tools and background tasks keep using
//! [`super::exec::exec_impl`] (the agent sandbox); nothing here changes them.

use std::collections::{BTreeMap, BTreeSet};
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
    /// The manifest's `exec.network_programs`: with `exec-network`, only
    /// these programs (as far as the grant keeps them) may connect; empty:
    /// every program.
    pub network_programs: Arc<Vec<String>>,
    /// The capabilities the manifest requests (the reply names refinements
    /// the operator left out of the grant).
    pub requested: Arc<BTreeSet<Capability>>,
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
    /// Working directory inside a granted path (the guard has resolved and
    /// checked it); default the caller's folder.
    #[serde(default)]
    cwd: Option<String>,
    /// A Peckboard folder id (capability `exec-folders`; not with `cwd`):
    /// the folder is the working directory and readable, not writable.
    #[serde(default)]
    folder_id: Option<String>,
    /// Small in-memory files, by name, written into the call's temp
    /// directory (mode 0600) and referenced from `args` as `{{file:NAME}}`;
    /// keeps secrets out of argv and the environment.
    #[serde(default)]
    files: BTreeMap<String, FileContent>,
}

/// Content of one in-memory file: text, or `{"base64": "…"}`.
#[derive(Deserialize)]
#[serde(untagged)]
enum FileContent {
    Text(String),
    Base64 { base64: String },
}

/// Most in-memory files one request may carry.
const MAX_FILES: usize = 16;
/// Largest in-memory file, bytes.
const MAX_FILE_BYTES: usize = 64 * 1024;
/// Directory under the call's temp directory holding the in-memory files.
const FILES_DIR: &str = "files";

fn valid_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Decode and check the request's files: names, count and sizes.
fn decode_files(files: &BTreeMap<String, FileContent>) -> Result<Vec<(String, Vec<u8>)>, String> {
    use base64::Engine as _;
    if files.len() > MAX_FILES {
        return Err(format!(
            "at most {MAX_FILES} files per program run ({} given)",
            files.len()
        ));
    }
    let mut out = Vec::with_capacity(files.len());
    for (name, content) in files {
        if !valid_file_name(name) {
            return Err(format!(
                "file name '{name}' must be 1-64 letters, digits, '-', '_' or '.', not starting with '.'"
            ));
        }
        let bytes = match content {
            FileContent::Text(s) => s.as_bytes().to_vec(),
            FileContent::Base64 { base64 } => base64::engine::general_purpose::STANDARD
                .decode(base64.trim())
                .map_err(|e| format!("file '{name}' is not valid base64: {e}"))?,
        };
        if bytes.len() > MAX_FILE_BYTES {
            return Err(format!(
                "file '{name}' has {} bytes; the limit is {MAX_FILE_BYTES}",
                bytes.len()
            ));
        }
        out.push((name.clone(), bytes));
    }
    Ok(out)
}

/// Replace every `{{file:NAME}}` in `args` with the file's path. A name
/// that is not one of `names` is an error.
fn substitute_files(args: &[String], dir: &Path, names: &[String]) -> Result<Vec<String>, String> {
    const OPEN: &str = "{{file:";
    args.iter()
        .map(|arg| {
            let mut out = String::with_capacity(arg.len());
            let mut rest = arg.as_str();
            while let Some(start) = rest.find(OPEN) {
                out.push_str(&rest[..start]);
                let after = &rest[start + OPEN.len()..];
                let Some(end) = after.find("}}") else {
                    return Err(format!("unterminated '{{{{file:' in argument '{arg}'"));
                };
                let name = &after[..end];
                if !names.iter().any(|n| n == name) {
                    return Err(format!(
                        "argument references file '{name}', which the request does not carry"
                    ));
                }
                out.push_str(&dir.join(name).to_string_lossy());
                rest = &after[end + 2..];
            }
            out.push_str(rest);
            Ok(out)
        })
        .collect()
}

/// Write the in-memory files into `<tmp>/files/` (directory 0700, files
/// 0600, never following or replacing an existing entry).
fn write_files(tmp: &Path, files: &[(String, Vec<u8>)]) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let dir = tmp.join(FILES_DIR);
    if files.is_empty() {
        return Ok(dir);
    }
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(&dir)?;
    for (name, bytes) in files {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        o.open(dir.join(name))?.write_all(bytes)?;
    }
    Ok(dir)
}

/// Refinements of `exec` the manifest requests and the operator left out,
/// in plain words (a program reply carries them, so a failure inside the
/// program can be traced to the missing permission).
fn not_granted(requested: &BTreeSet<Capability>, grant: &Grant) -> Vec<String> {
    [
        (
            Capability::ExecNetwork,
            "programs cannot open network connections",
        ),
        (
            Capability::ExecHomeRead,
            "programs cannot read your home folder beyond the granted paths",
        ),
        (
            Capability::ExecRealHome,
            "programs get a private temporary folder as HOME",
        ),
        (
            Capability::ExecUserEnv,
            "programs do not get your custom environment variables",
        ),
        (
            Capability::ExecFolders,
            "programs cannot run in a Peckboard folder named by the call",
        ),
    ]
    .into_iter()
    .filter(|(c, _)| requested.contains(c) && !grant.has(*c))
    .map(|(c, what)| format!("not granted: {c} ({what})"))
    .collect()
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

/// The directory of the Peckboard folder `id` (an exec request's
/// `folder_id`), canonical; an error for an unknown id or a folder whose
/// directory is missing.
fn named_folder_blocking(db: &Db, id: &str) -> Result<PathBuf, String> {
    let folder = match db.get_folder_blocking(id) {
        Ok(Some(f)) => f,
        Ok(None) => return Err(format!("unknown folder id '{id}'")),
        Err(e) => return Err(e.to_string()),
    };
    let dir = std::fs::canonicalize(&folder.path)
        .map_err(|e| format!("folder '{}' is unavailable: {e}", folder.path))?;
    if !dir.is_dir() {
        return Err(format!("folder '{}' is not a directory", dir.display()));
    }
    Ok(dir)
}

/// Who a call that names a Peckboard folder (`folder_id`) acts for.
#[derive(Debug, PartialEq, Eq)]
enum FolderActor {
    /// An authenticated user's request (`authority`: an authed route or
    /// page of a plugin granted `user-authority`); `require_auth` verified
    /// the user before the call. The user id does not reach the exec call.
    User,
    /// An MCP tool invocation from this session (its verified token).
    Session(String),
    /// The plugin's own identity only: schedules, timers, notifications,
    /// setup, public routes, or a user request without `user-authority`.
    PluginOnly,
}

fn folder_actor(caller: Option<&InvocationContext>) -> FolderActor {
    match caller {
        Some(c) if c.authority => FolderActor::User,
        Some(InvocationContext {
            session_id: Some(s),
            ..
        }) if !s.trim().is_empty() => FolderActor::Session(s.clone()),
        _ => FolderActor::PluginOnly,
    }
}

/// Whether `user` may access Peckboard folder `folder_id`. Folders are not
/// per-user today (`src/auth/access.rs`: any logged-in user may access any
/// folder; only sessions are per-user), so every existing user may. The one
/// place a per-user folder rule plugs in.
fn user_may_access_folder(_user: &crate::db::models::User, _folder_id: &str) -> bool {
    true
}

/// Refuse a `folder_id` the call's context may not access. A user request
/// may name a folder the user may access; an MCP invocation a folder the
/// calling session's owner may access (the session and its owner must still
/// exist; a session without an owner, a legacy row, is not narrowed by
/// user). A call with only the plugin's identity may not name a folder at
/// all: the grant lists no folders.
async fn check_folder_caller(
    db: &Db,
    caller: Option<&InvocationContext>,
    folder_id: &str,
) -> Result<(), String> {
    let session_id = match folder_actor(caller) {
        FolderActor::User => return Ok(()),
        FolderActor::Session(s) => s,
        FolderActor::PluginOnly => {
            return Err(format!(
                "folder_id '{folder_id}' needs a calling user or session; this call (a schedule, timer, notification or other call without a caller) may not name a Peckboard folder"
            ));
        }
    };
    let session = match db.get_session(&session_id).await {
        Ok(Some(s)) => s,
        Ok(None) => {
            return Err(format!(
                "folder_id '{folder_id}': the calling session '{session_id}' does not exist"
            ));
        }
        Err(e) => return Err(format!("folder_id '{folder_id}': {e}")),
    };
    let Some(owner) = session.user_id.as_deref() else {
        return Ok(());
    };
    match db.get_user(owner).await {
        Ok(Some(user)) if user_may_access_folder(&user, folder_id) => Ok(()),
        Ok(Some(_)) => Err(format!(
            "folder_id '{folder_id}' names a folder the calling session's owner may not access"
        )),
        Ok(None) => Err(format!(
            "folder_id '{folder_id}': the calling session's owner no longer exists"
        )),
        Err(e) => Err(format!("folder_id '{folder_id}': {e}")),
    }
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
    let files = match decode_files(&req.files) {
        Ok(f) => f,
        Err(e) => return error_json(e),
    };
    let granted = peckboard_plugin_runtime::paths::resolve_grants(&call.grant.paths);
    let protected = super::files::protected_dirs(&call.data_dir);
    // A working directory inside a granted path. The guard resolved and
    // checked it; check again against this host's view of the grant and
    // Peckboard's data directory (never a working directory).
    let work_dir = match req.cwd.as_deref() {
        None => None,
        Some(dir) => match peckboard_plugin_runtime::paths::check(
            dir,
            &granted,
            peckboard_plugin_runtime::paths::Access::Read,
        )
        .and_then(|p| peckboard_plugin_runtime::paths::refuse_protected(&p, &protected).map(|()| p))
        {
            Ok(p) if p.is_dir() => Some(p),
            Ok(p) => {
                return error_json(format!(
                    "working directory '{}' is not a directory",
                    p.display()
                ));
            }
            Err(e) => return call.refuse(format!("working directory: {e}")),
        },
    };
    // A Peckboard folder the call names (`exec-folders`): the working
    // directory, readable but not writable. The guard checked the
    // capability and the id; check both again here, and that the call's
    // user (or calling session's owner) may access the folder.
    let named_folder = match req.folder_id.as_deref() {
        None => None,
        Some(id) => {
            if !call.grant.has(Capability::ExecFolders) {
                return call.refuse(format!(
                    "folder_id '{id}' needs capability 'exec-folders', which is not granted"
                ));
            }
            if work_dir.is_some() {
                return call.refuse("pass either cwd or folder_id, not both".into());
            }
            if let Err(reason) = check_folder_caller(&call.db, call.caller.as_ref(), id).await {
                return call.refuse(reason);
            }
            let (db, id) = (call.db.clone(), id.to_string());
            match tokio::task::spawn_blocking(move || named_folder_blocking(&db, &id)).await {
                Ok(Ok(dir)) => {
                    // A folder at or inside the data directory is never a
                    // program's working directory either.
                    if let Err(e) = peckboard_plugin_runtime::paths::refuse_protected(
                        &peckboard_plugin_runtime::paths::resolve(&dir).unwrap_or(dir.clone()),
                        &protected,
                    ) {
                        return call.refuse(format!("folder: {e}"));
                    }
                    Some(dir)
                }
                Ok(Err(e)) => return error_json(e),
                Err(e) => return error_json(format!("resolving the folder failed: {e}")),
            }
        }
    };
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

    // In-memory files go into the temp directory; arguments name them as
    // `{{file:NAME}}`.
    let names: Vec<String> = files.iter().map(|(n, _)| n.clone()).collect();
    let args = match write_files(tmp.path(), &files)
        .map_err(|e| format!("could not write the request's files: {e}"))
        .and_then(|dir| substitute_files(&req.args, &dir, &names))
    {
        Ok(a) => a,
        Err(e) => {
            tmp.remove().await;
            return error_json(e);
        }
    };
    let mut read_paths: Vec<PathBuf> = granted
        .iter()
        .filter(|g| g.mode.can_read() && !g.mode.can_write())
        .map(|g| g.prefix.clone())
        .collect();
    // The named folder is read-only, unless it is the caller's own folder
    // (which keeps its read-write rule).
    if let Some(dir) = &named_folder
        && prepared.folder.as_ref() != Some(dir)
    {
        read_paths.push(dir.clone());
    }
    let network = grant.program_network(&call.network_programs, &command);
    let exec_profile = ExecProfile {
        data_dir: call.data_dir.clone(),
        tmp_dir: tmp.path().to_path_buf(),
        folder: prepared.folder.clone(),
        read_paths,
        write_paths: granted
            .iter()
            .filter(|g| g.mode.can_write())
            .map(|g| g.prefix.clone())
            .collect(),
        home_read: grant.has(Capability::ExecHomeRead),
        real_home: grant.has(Capability::ExecRealHome),
        // `exec-network`, and the manifest's `exec.network_programs` empty
        // or (as granted) naming this program.
        network,
        cwd: work_dir.clone().or_else(|| named_folder.clone()),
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
    let cwd = work_dir
        .or(named_folder)
        .or_else(|| prepared.folder.clone())
        .unwrap_or_else(|| tmp.path().to_path_buf());
    cmd.args(&args)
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
    let missing = not_granted(&call.requested, &grant);
    if !missing.is_empty() {
        v["not_granted"] = serde_json::json!(missing);
    }
    v.to_string()
}

#[cfg(test)]
mod file_tests {
    use super::*;

    #[test]
    fn files_are_named_in_arguments_and_checked() {
        let files: BTreeMap<String, FileContent> = serde_json::from_value(serde_json::json!({
            "cfg": "header = \"X-Api-Key: k\"",
            "key.bin": { "base64": "AAEC" }
        }))
        .unwrap();
        let decoded = decode_files(&files).unwrap();
        assert_eq!(decoded[1], ("key.bin".to_string(), vec![0, 1, 2]));
        let names: Vec<String> = decoded.iter().map(|(n, _)| n.clone()).collect();
        let dir = Path::new("/t/files");
        let args = substitute_files(
            &[
                "-K".into(),
                "{{file:cfg}}".into(),
                "--key={{file:key.bin}}".into(),
            ],
            dir,
            &names,
        )
        .unwrap();
        assert_eq!(args, ["-K", "/t/files/cfg", "--key=/t/files/key.bin"]);
        assert!(substitute_files(&["{{file:nope}}".into()], dir, &names).is_err());
        assert!(substitute_files(&["{{file:cfg".into()], dir, &names).is_err());

        let bad: BTreeMap<String, FileContent> =
            serde_json::from_value(serde_json::json!({ "../x": "a" })).unwrap();
        assert!(decode_files(&bad).is_err());
        let big: BTreeMap<String, FileContent> =
            serde_json::from_value(serde_json::json!({ "x": "a".repeat(MAX_FILE_BYTES + 1) }))
                .unwrap();
        assert!(decode_files(&big).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn files_are_written_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_files(tmp.path(), &[("s".into(), b"secret".to_vec())]).unwrap();
        let meta = std::fs::metadata(dir.join("s")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(std::fs::read(dir.join("s")).unwrap(), b"secret");
    }

    #[test]
    fn left_out_refinements_are_named() {
        let requested: BTreeSet<Capability> = [
            Capability::Exec,
            Capability::ExecNetwork,
            Capability::ExecHomeRead,
        ]
        .into();
        let mut grant = Grant::default();
        grant.capabilities.insert(Capability::Exec);
        grant.capabilities.insert(Capability::ExecHomeRead);
        let missing = not_granted(&requested, &grant);
        assert_eq!(missing.len(), 1);
        assert!(
            missing[0].starts_with("not granted: exec-network"),
            "{missing:?}"
        );
    }

    #[test]
    fn the_folder_actor_follows_the_call_scope() {
        let user = InvocationContext {
            session_id: Some("s1".into()),
            authority: true,
            ..Default::default()
        };
        assert_eq!(folder_actor(Some(&user)), FolderActor::User);
        let session = InvocationContext {
            session_id: Some("s1".into()),
            folder_id: Some("f".into()),
            ..Default::default()
        };
        assert_eq!(
            folder_actor(Some(&session)),
            FolderActor::Session("s1".into())
        );
        let no_session = InvocationContext {
            folder_id: Some("f".into()),
            ..Default::default()
        };
        assert_eq!(folder_actor(Some(&no_session)), FolderActor::PluginOnly);
        assert_eq!(folder_actor(None), FolderActor::PluginOnly);
    }

    #[tokio::test]
    async fn a_call_without_a_caller_may_not_name_a_folder() {
        let db = Db::in_memory().unwrap();
        let err = check_folder_caller(&db, None, "f1").await.unwrap_err();
        assert!(err.contains("without a caller"), "{err}");
        let unknown = InvocationContext {
            session_id: Some("gone".into()),
            ..Default::default()
        };
        let err = check_folder_caller(&db, Some(&unknown), "f1")
            .await
            .unwrap_err();
        assert!(err.contains("'gone' does not exist"), "{err}");
        let user = InvocationContext {
            authority: true,
            ..Default::default()
        };
        assert!(check_folder_caller(&db, Some(&user), "f1").await.is_ok());
    }

    /// A13 follow-up, Nit 3: the host's own recheck of a working directory
    /// applies the data-directory rule too (not only the guard): a `cwd`
    /// inside the data directory under a grant that covers it is refused
    /// and audited, and no program starts.
    #[tokio::test]
    async fn the_host_recheck_refuses_a_working_directory_in_the_data_dir() {
        use peckboard_plugin_runtime::manifest::{PathMode, PathRequest};
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let data = root.join("data");
        std::fs::create_dir_all(data.join("plugins")).unwrap();
        let mut grant = Grant::default();
        grant.capabilities.insert(Capability::Exec);
        grant.paths = vec![PathRequest {
            prefix: root.to_string_lossy().into_owned(),
            mode: PathMode::ReadWrite,
        }];
        let audit = Arc::new(peckboard_plugin_runtime::MemoryAudit::new());
        let call = ExecCall {
            db: Db::in_memory().unwrap(),
            data_dir: data.clone(),
            plugin_id: "p".into(),
            call_id: 1,
            grant: Arc::new(grant),
            declared_env: Arc::new(Vec::new()),
            network_programs: Arc::new(Vec::new()),
            requested: Arc::new(BTreeSet::new()),
            caller: None,
            audit: audit.clone(),
            hook: "mcp.tool.invoke".into(),
            import: "exec#exec".into(),
            capability: Some("exec".into()),
        };
        let input = serde_json::json!({
            "command": "true",
            "cwd": data.join("plugins").to_string_lossy(),
        })
        .to_string();
        let out = run(call, input, CancelToken::new()).await;
        assert!(out.contains("data directory"), "{out}");
        assert!(!out.contains("exit_code"), "a program ran: {out}");
        let denials = audit.denials();
        assert_eq!(denials.len(), 1, "{denials:?}");
        assert!(denials[0].detail.contains("working directory"));
    }
}

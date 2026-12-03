//! Host-level Google sign-in for Gemini CLI.
//!
//! Gemini CLI has no `login` subcommand. Its supported headless-host flow is
//! the ordinary interactive CLI with `NO_BROWSER=true`: it prints an OAuth
//! URL, then reads the returned authorization code from its terminal. We run
//! that exact flow in a PTY so Settings can bridge the URL and code without
//! accepting a browser-supplied command.
//!
//! Readiness is checked by starting a no-prompt ACP session. A nonempty
//! `sessionId` proves cached OAuth credentials are usable without spending a
//! model turn; a non-interactive unauthenticated process fails immediately.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex as StdMutex};
use std::time::Duration;

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, Notify};

use super::codex_login::strip_ansi;

const URL_TIMEOUT: Duration = Duration::from_secs(45);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const CODE_TIMEOUT: Duration = Duration::from_secs(90);
const AUTH_POLL_INTERVAL: Duration = Duration::from_millis(500);
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_CODE_LEN: usize = 4096;
const MAX_CAPTURE: usize = 128 * 1024;
const REJECTED_MARKER: &str = "Failed to authenticate with user code.";
const AUTH_METHOD_PROMPT: &str = "How would you like to authenticate for this project?";
const GOOGLE_AUTH_OPTION: &str = "1. Sign in with Google";

pub static GEMINI_LOGIN: LazyLock<GeminiLoginManager> = LazyLock::new(GeminiLoginManager::new);

#[derive(Clone, Debug, PartialEq, Eq)]
enum LoginPhase {
    WaitingForCode,
    CodeSubmitted,
    Verified,
    Failed(String),
    Exited,
    Replaced,
}

impl LoginPhase {
    fn error(&self) -> Option<String> {
        match self {
            Self::Failed(error) => Some(error.clone()),
            Self::Exited => {
                Some("Gemini CLI closed before sign-in could be verified. Start again.".into())
            }
            Self::Replaced => Some("A newer Gemini sign-in replaced this attempt.".into()),
            _ => None,
        }
    }
}

struct AttemptShared {
    phase: StdMutex<LoginPhase>,
    changed: Notify,
}

impl AttemptShared {
    fn new() -> Self {
        Self {
            phase: StdMutex::new(LoginPhase::WaitingForCode),
            changed: Notify::new(),
        }
    }

    fn phase(&self) -> LoginPhase {
        self.phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn submit(&self) -> anyhow::Result<()> {
        let mut phase = self
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*phase {
            LoginPhase::WaitingForCode => {
                *phase = LoginPhase::CodeSubmitted;
                self.changed.notify_waiters();
                Ok(())
            }
            current => Err(anyhow::anyhow!(
                "{}",
                current.error().unwrap_or_else(|| {
                    "No Gemini sign-in is waiting for an authorization code.".into()
                })
            )),
        }
    }

    fn fail(&self, error: impl Into<String>) {
        let mut phase = self
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            *phase,
            LoginPhase::WaitingForCode | LoginPhase::CodeSubmitted
        ) {
            *phase = LoginPhase::Failed(error.into());
            self.changed.notify_waiters();
        }
    }

    fn exit(&self) {
        let mut phase = self
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            *phase,
            LoginPhase::WaitingForCode | LoginPhase::CodeSubmitted
        ) {
            *phase = LoginPhase::Exited;
            self.changed.notify_waiters();
        }
    }

    fn replace(&self) {
        let mut phase = self
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !matches!(*phase, LoginPhase::Verified | LoginPhase::Failed(_)) {
            *phase = LoginPhase::Replaced;
            self.changed.notify_waiters();
        }
    }

    fn verify(&self) -> anyhow::Result<()> {
        let mut phase = self
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*phase {
            LoginPhase::CodeSubmitted | LoginPhase::Exited => {
                *phase = LoginPhase::Verified;
                self.changed.notify_waiters();
                Ok(())
            }
            LoginPhase::Verified => Ok(()),
            current => Err(anyhow::anyhow!(
                "{}",
                current.error().unwrap_or_else(|| {
                    "Gemini CLI sign-in no longer accepts verification. Start again.".into()
                })
            )),
        }
    }
}

struct LoginAttempt {
    id: u64,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
    cli_path: String,
    work_dir: PathBuf,
    shared: Arc<AttemptShared>,
}

struct LoginState {
    attempt: Option<LoginAttempt>,
    last_error: Option<String>,
}

pub struct GeminiLoginManager {
    state: Arc<Mutex<LoginState>>,
    start_lock: Mutex<()>,
    next_id: AtomicU64,
    login_timeout: Duration,
    code_timeout: Duration,
    auth_poll_interval: Duration,
}

impl GeminiLoginManager {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(LoginState {
                attempt: None,
                last_error: None,
            })),
            start_lock: Mutex::new(()),
            next_id: AtomicU64::new(1),
            login_timeout: LOGIN_TIMEOUT,
            code_timeout: CODE_TIMEOUT,
            auth_poll_interval: AUTH_POLL_INTERVAL,
        }
    }

    #[cfg(test)]
    fn with_timeouts(login_timeout: Duration, code_timeout: Duration) -> Self {
        Self {
            login_timeout,
            code_timeout,
            auth_poll_interval: Duration::from_millis(10),
            ..Self::new()
        }
    }

    /// Start Gemini CLI's manual Google OAuth flow and return its authorization
    /// URL. Any older attempt is killed first.
    pub async fn start(&self, cli_path: &str, work_dir: &Path) -> anyhow::Result<String> {
        let _start_guard = self.start_lock.lock().await;
        {
            let mut state = self.state.lock().await;
            if let Some(mut old) = state.attempt.take() {
                old.shared.replace();
                let _ = old.killer.kill();
            }
            state.last_error = None;
        }

        if tokio::fs::create_dir_all(work_dir).await.is_err() {
            let error = "Gemini CLI sign-in workspace is unavailable.";
            self.state.lock().await.last_error = Some(error.into());
            anyhow::bail!(error);
        }
        let cli_path = cli_path.to_string();
        let work_dir = work_dir.to_path_buf();
        let spawn_cli_path = cli_path.clone();
        let spawn_work_dir = work_dir.clone();
        let spawned = tokio::task::spawn_blocking(move || {
            let pty = native_pty_system().openpty(PtySize {
                rows: 24,
                // OAuth URLs are long. A wide terminal prevents the TUI from
                // wrapping one into fragments that browsers cannot open.
                cols: 4096,
                pixel_width: 0,
                pixel_height: 0,
            })?;
            let mut command = CommandBuilder::new(&spawn_cli_path);
            command.cwd(spawn_work_dir);
            command.env("NO_BROWSER", "true");
            command.env("NO_COLOR", "1");
            command.env("GOOGLE_GENAI_USE_GCA", "true");
            command.env("GEMINI_CLI_TRUST_WORKSPACE", "true");
            let child = pty.slave.spawn_command(command)?;
            drop(pty.slave);
            let writer = pty.master.take_writer()?;
            let reader = pty.master.try_clone_reader()?;
            Ok::<_, anyhow::Error>((child, writer, reader))
        })
        .await;
        let (mut child, mut writer, mut reader) = match spawned {
            Ok(Ok(spawned)) => spawned,
            Ok(Err(_)) | Err(_) => {
                let error = "Gemini CLI could not start sign-in. Start again.";
                self.state.lock().await.last_error = Some(error.into());
                anyhow::bail!(error);
            }
        };
        let mut stored_killer = child.clone_killer();
        let mut monitor_killer = child.clone_killer();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buf = [0_u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let mut captured = Vec::new();
        let mut selected_google = false;
        let url = tokio::time::timeout(URL_TIMEOUT, async {
            while let Some(chunk) = rx.recv().await {
                captured.extend_from_slice(&chunk);
                if captured.len() > MAX_CAPTURE {
                    let drop_len = captured.len() - MAX_CAPTURE;
                    captured.drain(..drop_len);
                }
                let output = String::from_utf8_lossy(&captured);
                if !selected_google
                    && output.contains(AUTH_METHOD_PROMPT)
                    && output.contains(GOOGLE_AUTH_OPTION)
                {
                    writer.write_all(b"\r").ok()?;
                    writer.flush().ok()?;
                    selected_google = true;
                }
                if let Some(url) = extract_auth_url(&output) {
                    return Some(url);
                }
            }
            None
        })
        .await;
        let Ok(Some(url)) = url else {
            let _ = stored_killer.kill();
            let error = "Gemini CLI did not provide an authorization link. Start again.";
            self.state.lock().await.last_error = Some(error.into());
            anyhow::bail!(error);
        };

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(AttemptShared::new());
        self.state.lock().await.attempt = Some(LoginAttempt {
            id,
            writer,
            killer: stored_killer,
            cli_path,
            work_dir,
            shared: shared.clone(),
        });

        let login_timeout = self.login_timeout;
        tokio::spawn(async move {
            let wait = tokio::task::spawn_blocking(move || child.wait());
            tokio::pin!(wait);
            let deadline = tokio::time::sleep(login_timeout);
            tokio::pin!(deadline);
            let mut tail = Vec::new();

            loop {
                tokio::select! {
                    _ = &mut deadline => {
                        let error = match shared.phase() {
                            LoginPhase::WaitingForCode => {
                                "Gemini CLI sign-in timed out. Start again."
                            }
                            _ => {
                                "Gemini CLI timed out while verifying sign-in. Start again."
                            }
                        };
                        shared.fail(error);
                        let _ = monitor_killer.kill();
                        break;
                    }
                    _ = &mut wait => {
                        shared.exit();
                        break;
                    }
                    chunk = rx.recv() => {
                        let Some(chunk) = chunk else {
                            continue;
                        };
                        tail.extend_from_slice(&chunk);
                        if tail.len() > 8192 {
                            tail.drain(..tail.len() - 4096);
                        }
                        if matches!(shared.phase(), LoginPhase::CodeSubmitted)
                            && String::from_utf8_lossy(&tail).contains(REJECTED_MARKER)
                        {
                            shared.fail(
                                "Gemini CLI rejected the authorization code. Start again.",
                            );
                            let _ = monitor_killer.kill();
                            break;
                        }
                    }
                }
            }
        });

        Ok(url)
    }

    /// Send the browser-returned authorization code and wait for a verifiable
    /// ACP authentication result. Raw CLI output is never returned or logged.
    pub async fn complete(&self, code: &str) -> anyhow::Result<()> {
        let code = validate_code(code)?;
        let (id, shared, cli_path, work_dir) = {
            let mut state = self.state.lock().await;
            let attempt = state
                .attempt
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("No Gemini sign-in is waiting for a code."))?;
            attempt.shared.submit()?;
            if let Err(error) = attempt
                .writer
                .write_all(format!("{code}\r\n").as_bytes())
                .and_then(|_| attempt.writer.flush())
            {
                attempt
                    .shared
                    .fail("Gemini CLI could not receive the authorization code. Start again.");
                let _ = attempt.killer.kill();
                return Err(anyhow::anyhow!(
                    "Gemini CLI could not receive the authorization code: {error}"
                ));
            }
            (
                attempt.id,
                attempt.shared.clone(),
                attempt.cli_path.clone(),
                attempt.work_dir.clone(),
            )
        };

        let deadline = tokio::time::Instant::now() + self.code_timeout;
        loop {
            match shared.phase() {
                LoginPhase::Verified => return Ok(()),
                LoginPhase::Failed(error) => return Err(anyhow::anyhow!(error)),
                LoginPhase::Replaced => {
                    return Err(anyhow::anyhow!(
                        "A newer Gemini sign-in replaced this attempt."
                    ));
                }
                LoginPhase::Exited => {
                    if auth_state(&cli_path, &work_dir).await == AuthState::SignedIn {
                        shared.verify()?;
                        self.kill_if_current(id).await;
                        return Ok(());
                    }
                    return Err(anyhow::anyhow!(
                        "Gemini CLI closed before sign-in could be verified. Start again."
                    ));
                }
                LoginPhase::WaitingForCode | LoginPhase::CodeSubmitted => {}
            }

            if auth_state(&cli_path, &work_dir).await == AuthState::SignedIn {
                shared.verify()?;
                self.kill_if_current(id).await;
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                shared.fail("Gemini CLI timed out while verifying sign-in. Start again.");
                self.kill_if_current(id).await;
                return Err(anyhow::anyhow!(
                    "Gemini CLI timed out while verifying sign-in. Start again."
                ));
            }

            let changed = shared.changed.notified();
            tokio::select! {
                _ = tokio::time::sleep(self.auth_poll_interval) => {}
                _ = changed => {}
            }
        }
    }

    pub async fn login_error(&self) -> Option<String> {
        let state = self.state.lock().await;
        state
            .attempt
            .as_ref()
            .and_then(|attempt| attempt.shared.phase().error())
            .or_else(|| state.last_error.clone())
    }

    async fn kill_if_current(&self, id: u64) {
        let mut state = self.state.lock().await;
        if let Some(attempt) = state.attempt.as_mut().filter(|attempt| attempt.id == id) {
            let _ = attempt.killer.kill();
        }
    }
}

pub(super) fn validate_code(code: &str) -> anyhow::Result<&str> {
    let code = code.trim();
    if code.is_empty() {
        anyhow::bail!("Authorization code is required.");
    }
    if code.len() > MAX_CODE_LEN || code.chars().any(char::is_control) {
        anyhow::bail!("Authorization code is not valid.");
    }
    Ok(code)
}

pub(super) fn extract_auth_url(output: &str) -> Option<String> {
    let clean = strip_ansi(output).replace('\r', "");
    let start = clean.find("https://accounts.google.com/")?;
    let rest = &clean[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
        .unwrap_or(rest.len());
    let url = rest[..end].trim_end_matches(|c| matches!(c, ')' | ']' | ',' | '.'));
    (!url.is_empty()).then(|| url.to_string())
}

#[derive(Debug, PartialEq, Eq)]
pub enum AuthState {
    SignedIn,
    SignedOut,
    Unavailable(String),
}

/// Start a no-prompt ACP session to validate cached Google credentials.
/// The session/new request refreshes credentials and reports signed-out as an
/// immediate JSON-RPC error; no model prompt or turn is sent.
pub async fn auth_state(cli_path: &str, work_dir: &Path) -> AuthState {
    if tokio::fs::create_dir_all(work_dir).await.is_err() {
        return AuthState::Unavailable("Gemini CLI sign-in workspace is unavailable.".into());
    }
    let mut cmd =
        crate::sandbox::SandboxedTokioCommand::new(cli_path, &crate::sandbox::SpawnScope::none());
    cmd.current_dir(work_dir)
        .arg("--acp")
        .arg("--extensions")
        .arg("none")
        .arg("--allowed-mcp-server-names")
        .arg("__peckboard_auth_probe__")
        .env("NO_BROWSER", "true")
        .env("NO_COLOR", "1")
        .env("GOOGLE_GENAI_USE_GCA", "true")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let Ok(mut child) = cmd.spawn() else {
        return AuthState::Unavailable("Gemini CLI could not check Google sign-in.".into());
    };
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.start_kill();
        return AuthState::Unavailable("Gemini CLI sign-in probe has no input stream.".into());
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.start_kill();
        return AuthState::Unavailable("Gemini CLI sign-in probe has no output stream.".into());
    };

    let initialize = serde_json::json!({
        "jsonrpc": "2.0",
        "id": "peckboard-auth-init",
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {},
        },
    });
    let session = serde_json::json!({
        "jsonrpc": "2.0",
        "id": "peckboard-auth-session",
        "method": "session/new",
        "params": {
            "cwd": work_dir.to_string_lossy(),
            "mcpServers": [],
        },
    });
    let requests = format!("{initialize}\n{session}\n");

    let probe = async {
        stdin.write_all(requests.as_bytes()).await.ok()?;
        stdin.flush().await.ok()?;

        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await.ok()? {
            let value: serde_json::Value = serde_json::from_str(&line).ok()?;
            if value.get("id").and_then(serde_json::Value::as_str) == Some("peckboard-auth-session")
            {
                return Some(
                    match (
                        value.get("error"),
                        value
                            .pointer("/result/sessionId")
                            .and_then(serde_json::Value::as_str),
                    ) {
                        (None, Some(id)) if !id.trim().is_empty() => AuthState::SignedIn,
                        (Some(error), _)
                            if error.get("code").and_then(serde_json::Value::as_i64)
                                == Some(-32000) =>
                        {
                            AuthState::SignedOut
                        }
                        _ => AuthState::Unavailable(
                            "Gemini CLI did not return a valid sign-in session.".into(),
                        ),
                    },
                );
            }
        }
        None
    };

    let state = match tokio::time::timeout(STATUS_TIMEOUT, probe).await {
        Ok(Some(state)) => state,
        Ok(None) => {
            AuthState::Unavailable("Gemini CLI closed before reporting sign-in state.".into())
        }
        Err(_) => {
            AuthState::Unavailable("Gemini CLI timed out while checking Google sign-in.".into())
        }
    };
    let _ = child.start_kill();
    let _ = child.wait().await;
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_google_oauth_url_through_terminal_codes() {
        let text = "\u{1b}[36mOpen this URL:\u{1b}[0m\r\nhttps://accounts.google.com/o/oauth2/v2/auth?client_id=x&state=y\r\n";
        assert_eq!(
            extract_auth_url(text).as_deref(),
            Some("https://accounts.google.com/o/oauth2/v2/auth?client_id=x&state=y")
        );
    }

    #[test]
    fn authorization_code_rejects_empty_control_or_oversized_input() {
        assert!(validate_code(" abc123 ").is_ok());
        assert!(validate_code("").is_err());
        assert!(validate_code("abc\ndef").is_err());
        assert!(validate_code(&"x".repeat(MAX_CODE_LEN + 1)).is_err());
    }

    #[cfg(unix)]
    fn write_fake_cli(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let cli = dir.join("gemini");
        std::fs::write(
            &cli,
            r#"#!/bin/sh
if [ "${1-}" = "--acp" ]; then
    IFS= read -r _request
    printf '%s\n' '{"jsonrpc":"2.0","id":"peckboard-auth-init","result":{}}'
    IFS= read -r _request
    if [ -f "$PWD/hold-auth-response" ]; then
        : > "$PWD/auth-probe-started"
        while [ ! -f "$PWD/release-auth-response" ]; do sleep 0.01; done
        printf '%s\n' '{"jsonrpc":"2.0","id":"peckboard-auth-session","result":{"sessionId":"delayed-session"}}'
    elif [ -f "$PWD/malformed-auth-response" ]; then
        printf '%s\n' '{"jsonrpc":"2.0","id":"peckboard-auth-session","result":null}'
    elif [ -f "$PWD/authenticated" ]; then
        printf '%s\n' '{"jsonrpc":"2.0","id":"peckboard-auth-session","result":{"sessionId":"signed-in-session"}}'
    else
        printf '%s\n' '{"jsonrpc":"2.0","id":"peckboard-auth-session","error":{"code":-32000}}'
    fi
    exit 0
fi
printf '%s\n' 'How would you like to authenticate for this project?'
printf '%s\n' '1. Sign in with Google'
IFS= read -r _selection
printf '%s\n' 'https://accounts.google.com/o/oauth2/v2/auth?client_id=test&state=test'
IFS= read -r code
: > "$PWD/code-submitted"
case "$code" in
    accepted-code*)
        : > "$PWD/authenticated"
        ;;
    rejected-code*)
        printf '%s\n' 'Failed to authenticate with authorization code: invalid_grant' >&2
        printf '%s\n' 'Failed to authenticate with user code. Retrying...' >&2
        ;;
esac
IFS= read -r _hold
"#,
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        cli
    }

    #[cfg(unix)]
    fn write_exiting_cli(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let cli = dir.join("gemini-exits");
        std::fs::write(
            &cli,
            r#"#!/bin/sh
printf '%s\n' 'https://accounts.google.com/o/oauth2/v2/auth?client_id=test&state=test'
exit 7
"#,
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        cli
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_session_probe_reports_cached_oauth_state() {
        let dir = tempfile::tempdir().unwrap();
        let cli = write_fake_cli(dir.path());

        assert_eq!(
            auth_state(cli.to_str().unwrap(), dir.path()).await,
            AuthState::SignedOut
        );
        std::fs::write(dir.path().join("malformed-auth-response"), "").unwrap();
        assert!(matches!(
            auth_state(cli.to_str().unwrap(), dir.path()).await,
            AuthState::Unavailable(_)
        ));
        std::fs::remove_file(dir.path().join("malformed-auth-response")).unwrap();
        std::fs::write(dir.path().join("authenticated"), "").unwrap();
        assert_eq!(
            auth_state(cli.to_str().unwrap(), dir.path()).await,
            AuthState::SignedIn
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejected_authorization_code_is_terminal_and_retryable() {
        let dir = tempfile::tempdir().unwrap();
        let cli = write_fake_cli(dir.path());
        let manager =
            GeminiLoginManager::with_timeouts(Duration::from_secs(2), Duration::from_secs(2));

        manager
            .start(cli.to_str().unwrap(), dir.path())
            .await
            .unwrap();
        let error = manager.complete("rejected-code").await.unwrap_err();
        assert!(error.to_string().contains("rejected"));
        assert!(!error.to_string().contains("rejected-code"));
        assert_eq!(manager.login_error().await, Some(error.to_string()));

        manager
            .start(cli.to_str().unwrap(), dir.path())
            .await
            .unwrap();
        manager.complete("accepted-code").await.unwrap();
        assert_eq!(manager.login_error().await, None);
    }

    #[cfg(unix)]
    async fn wait_for_terminal_attempt(manager: &GeminiLoginManager) {
        let attempt = manager
            .state
            .lock()
            .await
            .attempt
            .as_ref()
            .unwrap()
            .shared
            .clone();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let changed = attempt.changed.notified();
                if attempt.phase().error().is_some() {
                    break;
                }
                changed.await;
            }
        })
        .await
        .expect("sign-in attempt never reached a terminal error");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn waiting_attempt_timeout_is_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let cli = write_fake_cli(dir.path());
        let manager =
            GeminiLoginManager::with_timeouts(Duration::from_millis(50), Duration::from_secs(1));

        manager
            .start(cli.to_str().unwrap(), dir.path())
            .await
            .unwrap();
        wait_for_terminal_attempt(&manager).await;
        assert_eq!(
            manager.login_error().await.as_deref(),
            Some("Gemini CLI sign-in timed out. Start again.")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exited_attempt_is_terminal_and_allows_retry() {
        let dir = tempfile::tempdir().unwrap();
        let exiting = write_exiting_cli(dir.path());
        let cli = write_fake_cli(dir.path());
        let manager =
            GeminiLoginManager::with_timeouts(Duration::from_secs(2), Duration::from_secs(2));

        manager
            .start(exiting.to_str().unwrap(), dir.path())
            .await
            .unwrap();
        wait_for_terminal_attempt(&manager).await;
        assert!(
            manager
                .login_error()
                .await
                .is_some_and(|error| error.contains("closed"))
        );

        manager
            .start(cli.to_str().unwrap(), dir.path())
            .await
            .unwrap();
        manager.complete("accepted-code").await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn replaced_attempt_fails_its_waiter_without_poisoning_retry() {
        let dir = tempfile::tempdir().unwrap();
        let cli = write_fake_cli(dir.path());
        let manager = Arc::new(GeminiLoginManager::with_timeouts(
            Duration::from_secs(2),
            Duration::from_secs(2),
        ));

        manager
            .start(cli.to_str().unwrap(), dir.path())
            .await
            .unwrap();
        let old_manager = manager.clone();
        let old = tokio::spawn(async move { old_manager.complete("pending-code").await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !dir.path().join("code-submitted").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        manager
            .start(cli.to_str().unwrap(), dir.path())
            .await
            .unwrap();
        let error = old.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("replaced"));

        manager.complete("accepted-code").await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn replaced_attempt_rejects_a_late_successful_probe() {
        let dir = tempfile::tempdir().unwrap();
        let cli = write_fake_cli(dir.path());
        let manager = Arc::new(GeminiLoginManager::with_timeouts(
            Duration::from_secs(10),
            Duration::from_secs(5),
        ));
        std::fs::write(dir.path().join("hold-auth-response"), "").unwrap();
        manager
            .start(cli.to_str().unwrap(), dir.path())
            .await
            .unwrap();
        let old_manager = manager.clone();
        let old = tokio::spawn(async move { old_manager.complete("pending-code").await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !dir.path().join("auth-probe-started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        manager
            .start(cli.to_str().unwrap(), dir.path())
            .await
            .unwrap();
        std::fs::write(dir.path().join("release-auth-response"), "").unwrap();
        let error = old.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("replaced"));

        std::fs::remove_file(dir.path().join("hold-auth-response")).unwrap();
        manager.complete("accepted-code").await.unwrap();
    }

    #[tokio::test]
    async fn failed_acp_spawn_is_reported_as_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-gemini");
        assert!(matches!(
            auth_state(missing.to_str().unwrap(), dir.path()).await,
            AuthState::Unavailable(_)
        ));
    }
}

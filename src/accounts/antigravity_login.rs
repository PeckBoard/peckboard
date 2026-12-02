//! Host Google sign-in via the Antigravity CLI's terminal code flow.
//! The CLI owns the OAuth exchange and credential storage.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use uuid::Uuid;

use super::codex_login::spawn_line_forwarder;
use super::gemini_login::AuthState;
use super::gemini_login::{extract_auth_url, validate_code};
use crate::sandbox::{SandboxedTokioCommand, SpawnScope};

const URL_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(45);

struct Attempt {
    id: String,
    code: Option<oneshot::Sender<String>>,
    task: JoinHandle<Result<()>>,
}

static LOGIN: Mutex<Option<Attempt>> = Mutex::const_new(None);

#[derive(Serialize)]
pub struct LoginLink {
    url: String,
    attempt_id: String,
}

pub async fn start(cli: &str, work_dir: &Path) -> Result<LoginLink> {
    let mut login = LOGIN.lock().await;
    if let Some(previous) = login.take() {
        previous.task.abort();
        let _ = previous.task.await;
    }
    tokio::fs::create_dir_all(work_dir).await?;
    let mut child = SandboxedTokioCommand::new(cli, &SpawnScope::none())
        .args(["acp", "--login"])
        .current_dir(work_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Antigravity could not start sign-in.")?;
    let mut stdin = child.stdin.take().context("Missing sign-in input.")?;
    let (tx, mut output) = tokio::sync::mpsc::unbounded_channel();
    spawn_line_forwarder(
        child.stdout.take().context("Missing sign-in output.")?,
        tx.clone(),
    );
    spawn_line_forwarder(child.stderr.take().context("Missing sign-in output.")?, tx);
    let url = timeout(URL_TIMEOUT, async {
        while let Some(line) = output.recv().await {
            if let Some(url) = extract_auth_url(&line) {
                return Some(url);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
    .context("Antigravity did not provide a Google sign-in link. Start again.")?;

    let (code, receive_code) = oneshot::channel::<String>();
    let id = Uuid::new_v4().to_string();
    let task = tokio::spawn(async move {
        // Drain both pipes without retaining or exposing OAuth output.
        let drain = async { while output.recv().await.is_some() {} };
        let exchange = async {
            let code = tokio::select! {
                result = receive_code => result.context("Sign-in was replaced.")?,
                _ = child.wait() => bail!("Antigravity closed before receiving a code. Start again."),
            };
            timeout(EXCHANGE_TIMEOUT, async {
                stdin.write_all(code.as_bytes()).await?;
                stdin.write_all(b"\n").await?;
                drop(stdin);
                if !child.wait().await?.success() {
                    bail!("Antigravity could not sign in with that code. Start again.");
                }
                Ok(())
            })
            .await
            .context("Antigravity timed out verifying the code. Start again.")?
        };
        tokio::pin!(exchange);
        timeout(LOGIN_TIMEOUT, async {
            tokio::select! {
                result = &mut exchange => result,
                _ = drain => exchange.await,
            }
        })
        .await
        .context("Antigravity sign-in expired. Start again.")?
    });
    *login = Some(Attempt {
        id: id.clone(),
        code: Some(code),
        task,
    });
    Ok(LoginLink {
        url,
        attempt_id: id,
    })
}

pub async fn complete(id: &str, code: &str) -> Result<()> {
    let code = validate_code(code)?;
    let mut login = LOGIN.lock().await;
    let attempt = login
        .as_mut()
        .filter(|attempt| attempt.id == id)
        .context("This Antigravity sign-in is no longer active. Start again.")?;
    let sender = attempt
        .code
        .take()
        .context("This code was already submitted.")?;
    let _ = sender.send(code.to_owned());
    let result = (&mut attempt.task).await;
    *login = None;
    result.map_err(|_| anyhow!("Antigravity sign-in was interrupted. Start again."))?
}

pub async fn login_error() -> Option<String> {
    let login = LOGIN.try_lock().ok()?;
    if !login.as_ref()?.task.is_finished() {
        return None;
    }
    // Retain the finished attempt so every open dialog can see it expired.
    Some("Antigravity sign-in has closed. Start again.".into())
}

/// Check ACP authentication without starting a model turn.
pub(crate) async fn auth_state(cli_path: &str, work_dir: &Path) -> AuthState {
    if tokio::fs::create_dir_all(work_dir).await.is_err() {
        return AuthState::Unavailable("The CLI sign-in workspace is unavailable.".into());
    }
    let mut cmd =
        crate::sandbox::SandboxedTokioCommand::new(cli_path, &crate::sandbox::SpawnScope::none());
    cmd.arg("acp")
        .current_dir(work_dir)
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let Ok(mut child) = cmd.spawn() else {
        return AuthState::Unavailable("The CLI could not check Google sign-in.".into());
    };
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.start_kill();
        return AuthState::Unavailable("The CLI sign-in probe has no input stream.".into());
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.start_kill();
        return AuthState::Unavailable("The CLI sign-in probe has no output stream.".into());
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
        "method": "session/list",
        "params": {},
    });
    let probe = async {
        stdin
            .write_all(format!("{initialize}\n").as_bytes())
            .await
            .ok()?;

        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await.ok()? {
            let value: serde_json::Value = serde_json::from_str(&line).ok()?;
            match value["id"].as_str() {
                Some("peckboard-auth-init") if value["result"].is_object() => {
                    stdin
                        .write_all(format!("{session}\n").as_bytes())
                        .await
                        .ok()?;
                }
                Some("peckboard-auth-session") => {
                    if value.pointer("/error/code").and_then(|v| v.as_i64()) == Some(-32000) {
                        return Some(AuthState::SignedOut);
                    }
                    let valid = value["result"]["sessions"].is_array();
                    return Some(if valid && value.get("error").is_none() {
                        AuthState::SignedIn
                    } else {
                        AuthState::Unavailable("The CLI returned an invalid sign-in status.".into())
                    });
                }
                _ => {}
            }
        }
        None
    };

    let state = match tokio::time::timeout(URL_TIMEOUT, probe).await {
        Ok(Some(state)) => state,
        Ok(None) => AuthState::Unavailable("The CLI closed before reporting sign-in state.".into()),
        Err(_) => AuthState::Unavailable("The CLI timed out while checking Google sign-in.".into()),
    };
    let _ = child.start_kill();
    let _ = child.wait().await;
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn codes_only_reach_the_attempt_that_requested_them() {
        let (code, received) = oneshot::channel();
        let task = tokio::spawn(async move {
            assert_eq!(received.await?, "accepted");
            Ok(())
        });
        *LOGIN.lock().await = Some(Attempt {
            id: "current".into(),
            code: Some(code),
            task,
        });
        assert!(complete("previous", "stale").await.is_err());
        assert!(complete("current", "invalid\ncode").await.is_err());
        complete("current", "accepted").await.unwrap();
        assert!(complete("current", "reused").await.is_err());
    }
}

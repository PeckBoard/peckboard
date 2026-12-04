//! Host side of the native provider runner protocol.

use std::io::{self, BufReader};
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peck_provider_protocol::{
    Description, HostFrame, PROTOCOL_VERSION, Request, RunnerFrame, read_frame, write_frame,
};
use serde_json::Value;

use crate::plugin::provider_packages::StagedProvider;
use crate::sandbox::{SandboxedCommand, SpawnScope};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const METADATA_TIMEOUT: Duration = Duration::from_secs(25);
const STOP_GRACE: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(100);

const PROBE_CACHE_GET: &str = "peckboard_provider_antigravity_probe_cache_get";
const PROBE_CACHE_PUT: &str = "peckboard_provider_antigravity_probe_cache_put";

struct CachedProbe {
    executable: String,
    completed_at: Instant,
    session: Value,
}

#[derive(Default)]
struct AntigravityProbeCache {
    last: Option<CachedProbe>,
}

impl AntigravityProbeCache {
    fn call(&mut self, name: &str, input: &str, now: Instant) -> Result<Value, String> {
        let mut input: Value =
            serde_json::from_str(input).map_err(|e| format!("invalid probe cache request: {e}"))?;
        let executable = input["executable"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("missing probe executable")?;
        if name == PROBE_CACHE_GET {
            if let Some(entry) = &self.last
                && entry.executable == executable
                && now.duration_since(entry.completed_at) < Duration::from_secs(30)
            {
                return Ok(serde_json::json!({"session":entry.session}));
            }
            return Ok(serde_json::json!({}));
        }

        let executable = executable.to_owned();
        let session = input
            .get_mut("session")
            .filter(|v| v.is_object() || v.is_null())
            .ok_or("invalid probe session")?
            .take();
        self.last = Some(CachedProbe {
            executable,
            completed_at: now,
            session,
        });
        Ok(serde_json::json!({}))
    }
}
#[derive(Clone)]
pub(crate) struct PackagedProvider {
    package: StagedProvider,
    antigravity_cache: Option<Arc<Mutex<AntigravityProbeCache>>>,
    pub(crate) description: Description,
}

impl PackagedProvider {
    pub(crate) async fn probe(package: StagedProvider) -> anyhow::Result<Self> {
        tokio::task::spawn_blocking(move || {
            let description = exchange(&package, Request::Describe, None, None, || false)
                .map_err(anyhow::Error::msg)?;
            let description: Description = serde_json::from_value(description)?;
            anyhow::ensure!(
                description.manifest.is_object(),
                "provider '{}' returned an invalid manifest",
                package.id
            );
            Ok(Self {
                antigravity_cache: (package.id == "antigravity").then(Default::default),
                package,
                description,
            })
        })
        .await?
    }

    pub(crate) fn version(&self) -> &str {
        &self.package.version
    }

    pub(crate) fn models(&self, host: peck_plugin_native_host::HostFn) -> Option<Value> {
        // Keep the lock across get, sandboxed discovery, and put. Concurrent
        // Models processes for this package must see the preceding result.
        let mut cache = self
            .antigravity_cache
            .as_ref()
            .map(|c| c.lock().unwrap_or_else(|e| e.into_inner()));
        match exchange(
            &self.package,
            Request::Models,
            Some(host),
            cache.as_deref_mut(),
            || false,
        ) {
            Ok(value) if value.is_null() => None,
            Ok(value) => Some(value),
            Err(error) => {
                tracing::warn!(provider = %self.package.id, "provider model refresh failed: {error}");
                None
            }
        }
    }

    pub(crate) fn send(
        &self,
        payload: Value,
        host: peck_plugin_native_host::HostFn,
        should_stop: impl FnMut() -> bool,
    ) -> Result<(), String> {
        exchange(
            &self.package,
            Request::Send { payload },
            Some(host),
            None,
            should_stop,
        )
        .map(|_| ())
    }
}

fn verify_ready(frame: RunnerFrame, id: &str, version: &str) -> Result<(), String> {
    match frame {
        RunnerFrame::Ready {
            protocol,
            provider_id,
            version: runner_version,
        } if protocol == PROTOCOL_VERSION && provider_id == id && runner_version == version => {
            Ok(())
        }
        RunnerFrame::Ready {
            protocol,
            provider_id,
            version: runner_version,
        } => Err(format!(
            "provider runner identified as {provider_id} {runner_version} (protocol {protocol}), expected {id} {version} (protocol {PROTOCOL_VERSION})"
        )),
        _ => Err("provider runner did not send a handshake".into()),
    }
}

fn exchange(
    package: &StagedProvider,
    request: Request,
    host: Option<peck_plugin_native_host::HostFn>,
    mut cache: Option<&mut AntigravityProbeCache>,
    mut should_stop: impl FnMut() -> bool,
) -> Result<Value, String> {
    let mut process = Runner::spawn(package).map_err(|e| format!("start provider runner: {e}"))?;
    let ready = process.receive(Some(Instant::now() + STARTUP_TIMEOUT), &mut should_stop)?;
    verify_ready(ready, &package.id, &package.version)?;
    let deadline =
        (!matches!(request, Request::Send { .. })).then(|| Instant::now() + METADATA_TIMEOUT);
    process.send(HostFrame::Run { request })?;
    loop {
        match process.receive(deadline, &mut should_stop)? {
            RunnerFrame::HostCall { name, input } => {
                let host = host
                    .as_ref()
                    .ok_or("provider runner called Peckboard while describing its package")?;
                process.send(HostFrame::HostResult {
                    result: match name.as_str() {
                        PROBE_CACHE_GET | PROBE_CACHE_PUT => cache
                            .as_deref_mut()
                            .ok_or_else(|| "probe cache unavailable for this hook".to_owned())
                            .and_then(|cache| cache.call(&name, &input, Instant::now()))
                            .unwrap_or_else(|error| serde_json::json!({"error": error}))
                            .to_string(),
                        _ => host(&name, &input),
                    },
                })?;
            }
            RunnerFrame::Result { result } => return result,
            RunnerFrame::Ready { .. } => {
                return Err("unexpected second provider runner handshake".into());
            }
        }
    }
}

struct Runner {
    child: Child,
    stop_at: Option<Instant>,
    input: Option<SyncSender<HostFrame>>,
    output: Option<Receiver<io::Result<RunnerFrame>>>,
}

impl Runner {
    fn spawn(package: &StagedProvider) -> io::Result<Self> {
        let scope = SpawnScope::none().provider_executable(&package.path);
        let mut command = SandboxedCommand::new(&package.path, &scope);
        let sandbox_env: Vec<_> = command
            .get_envs()
            .filter_map(|(key, value)| Some((key.to_owned(), value?.to_owned())))
            .collect();
        command.env_clear();
        for key in [
            "HOME",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "SystemRoot",
            "WINDIR",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_RUNTIME_DIR",
            "PATH",
            "PATHEXT",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "TMP",
            "TEMP",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let provider_env: &[&str] = match package.id.as_str() {
            "claude" => &[
                "PECKBOARD_CLAUDE_MODEL_DISCOVERY",
                "ANTHROPIC_DEFAULT_OPUS_MODEL",
                "ANTHROPIC_DEFAULT_SONNET_MODEL",
                "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            ],
            "antigravity" => &[
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "NO_PROXY",
                "http_proxy",
                "https_proxy",
                "no_proxy",
                "SSL_CERT_FILE",
                "SSL_CERT_DIR",
            ],
            _ => &[],
        };
        for key in provider_env {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command.envs(sandbox_env);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut *command, 0);
        let mut process = Self {
            child: command.spawn()?,
            stop_at: None,
            input: None,
            output: None,
        };

        let mut stdin = process.child.stdin.take().expect("piped stdin");
        let stdout = process.child.stdout.take().expect("piped stdout");
        let (input, incoming) = mpsc::sync_channel(1);

        let (outgoing, output) = mpsc::sync_channel(1);
        let io_errors = outgoing.clone();
        std::thread::Builder::new()
            .name("provider-runner-input".into())
            .spawn(move || {
                for frame in incoming {
                    if let Err(error) = write_frame(&mut stdin, &frame) {
                        let _ = io_errors.send(Err(error));
                        break;
                    }
                }
            })?;
        std::thread::Builder::new()
            .name("provider-runner-output".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_frame(&mut reader) {
                        Ok(Some(frame)) => {
                            if outgoing.send(Ok(frame)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            let _ = outgoing.send(Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "provider runner exited before replying",
                            )));
                            break;
                        }
                        Err(error) => {
                            let _ = outgoing.send(Err(error));
                            break;
                        }
                    }
                }
            })?;
        process.input = Some(input);
        process.output = Some(output);
        Ok(process)
    }

    fn send(&self, frame: HostFrame) -> Result<(), String> {
        self.input
            .as_ref()
            .expect("runner input connected")
            .try_send(frame)
            .map_err(|e| format!("send provider runner frame: {e}"))
    }

    fn receive(
        &mut self,
        deadline: Option<Instant>,
        should_stop: &mut impl FnMut() -> bool,
    ) -> Result<RunnerFrame, String> {
        let output = self.output.as_ref().expect("runner output connected");
        loop {
            let now = Instant::now();
            if self.stop_at.is_none() && should_stop() {
                self.stop_at = Some(now + STOP_GRACE);
            }
            if self.stop_at.is_some_and(|stop_at| now >= stop_at) {
                return Err("interrupted".into());
            }
            if deadline.is_some_and(|deadline| now >= deadline) {
                return Err("provider runner timed out".into());
            }
            match output.recv_timeout(POLL_INTERVAL) {
                Ok(frame) => {
                    return frame.map_err(|error| {
                        if self.stop_at.is_some() {
                            "interrupted".into()
                        } else {
                            format!("provider runner transport: {error}")
                        }
                    });
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("provider runner exited before replying".into());
                }
            }
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.input.take();
        self.output.take();
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(self.child.id()) {
            // The runner leads a group and is still unreaped, so its group ID cannot be reused.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_probe_cache_keys_and_expires_raw_sessions_including_null() {
        let now = Instant::now();
        let key = r#"{"executable":"agy"}"#;
        let other = r#"{"executable":"other-agy"}"#;
        let mut cache = AntigravityProbeCache::default();
        for raw in [serde_json::json!({"sessionId":"private"}), Value::Null] {
            let put = serde_json::json!({"executable":"agy","session":raw}).to_string();
            cache.call(PROBE_CACHE_PUT, &put, now).unwrap();
            assert_eq!(
                cache
                    .call(PROBE_CACHE_GET, key, now + Duration::from_secs(29))
                    .unwrap(),
                serde_json::json!({"session": raw})
            );
            assert_eq!(
                cache.call(PROBE_CACHE_GET, other, now).unwrap(),
                serde_json::json!({})
            );
            assert_eq!(
                cache
                    .call(PROBE_CACHE_GET, key, now + Duration::from_secs(30))
                    .unwrap(),
                serde_json::json!({})
            );
        }
    }

    #[test]
    fn handshake_requires_the_signed_provider_identity_and_protocol() {
        let valid = RunnerFrame::Ready {
            protocol: PROTOCOL_VERSION,
            provider_id: "mock".into(),
            version: "1.2.3".into(),
        };
        assert!(verify_ready(valid, "mock", "1.2.3").is_ok());

        let wrong_protocol = RunnerFrame::Ready {
            protocol: PROTOCOL_VERSION + 1,
            provider_id: "mock".into(),
            version: "1.2.3".into(),
        };
        assert!(verify_ready(wrong_protocol, "mock", "1.2.3").is_err());
        let wrong_provider = RunnerFrame::Ready {
            protocol: PROTOCOL_VERSION,
            provider_id: "codex".into(),
            version: "1.2.3".into(),
        };
        assert!(verify_ready(wrong_provider, "mock", "1.2.3").is_err());
        let wrong_version = RunnerFrame::Ready {
            protocol: PROTOCOL_VERSION,
            provider_id: "mock".into(),
            version: "1.2.4".into(),
        };
        assert!(verify_ready(wrong_version, "mock", "1.2.3").is_err());
    }
}

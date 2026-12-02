//! Native ACP model discovery runs without a project, prompt, or MCP servers.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::host;
use crate::protocol::{initialization, request};

const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
const CACHE_TTL: Duration = Duration::from_secs(30);
const MAX_FRAME_BYTES: u64 = 256 * 1024;

struct CachedProbe {
    executable: String,
    completed_at: Instant,
    session: Option<Value>,
}

static CACHE: Mutex<Option<CachedProbe>> = Mutex::new(None);

pub fn session(
    cli: &str,
    command: impl FnOnce(&str, &std::path::Path) -> Command,
) -> Option<Value> {
    let executable = host::cli_executable(cli);
    // Collapse concurrent model-list requests into one bounded probe.
    let mut cache = CACHE.lock().ok()?;
    if let Some(entry) = cache.as_ref()
        && entry.executable == executable
        && entry.completed_at.elapsed() < CACHE_TTL
    {
        return entry.session.clone();
    }
    let session = run(|cwd| command(&executable, cwd), PROBE_TIMEOUT);
    *cache = Some(CachedProbe {
        executable,
        completed_at: Instant::now(),
        session: session.clone(),
    });
    session
}

fn run(command: impl FnOnce(&std::path::Path) -> Command, timeout: Duration) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    let workspace = tempfile::Builder::new()
        .prefix("peckboard-agy-")
        .tempdir()
        .ok()?;
    let cwd = workspace.path().canonicalize().ok()?;
    let mut command = command(&cwd);
    command
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = ProbeChild(command.spawn().ok()?);
    let mut input = child.0.stdin.take()?;
    let mut output = BufReader::new(child.0.stdout.take()?);
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("antigravity-model-probe".into())
        .spawn(move || {
            let Some(init) = exchange(
                &mut input,
                &mut output,
                request(1, "initialize", initialization()),
            ) else {
                return;
            };
            if init["protocolVersion"] != 1 {
                return;
            }
            let Some(session) = exchange(
                &mut input,
                &mut output,
                request(2, "session/new", json!({"cwd": cwd, "mcpServers": []})),
            ) else {
                return;
            };
            let Some(id) = session["sessionId"].as_str().filter(|id| !id.is_empty()) else {
                return;
            };
            let close = request(3, "session/close", json!({"sessionId": id}));
            if tx.send(session).is_err() {
                return;
            }
            if init["agentCapabilities"]["sessionCapabilities"]["close"].is_object() {
                let _ = exchange(&mut input, &mut output, close);
            }
        })
        .ok()?;
    let session = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()?;
    // Disconnection means the protocol thread finished. Keep the catalog
    // even when the server stalls during its optional close handshake.
    let remaining = deadline.saturating_duration_since(Instant::now());
    let _ = rx.recv_timeout(remaining.min(CLOSE_TIMEOUT));
    Some(session)
}

fn exchange(input: &mut impl Write, output: &mut impl BufRead, request: Value) -> Option<Value> {
    writeln!(input, "{request}").ok()?;
    input.flush().ok()?;
    let mut line = String::new();
    loop {
        line.clear();
        let length = (&mut *output)
            .take(MAX_FRAME_BYTES + 1)
            .read_line(&mut line)
            .ok()?;
        if length == 0 || length as u64 > MAX_FRAME_BYTES {
            return None;
        }
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if frame["jsonrpc"] != "2.0" {
            continue;
        }
        if frame["method"].is_string() {
            if frame.get("id").is_some() {
                // A catalog probe never performs client-side actions.
                return None;
            }
            continue;
        }
        if frame["id"] == request["id"] {
            return frame
                .get("result")
                .filter(|result| result.is_object())
                .cloned();
        }
    }
}

struct ProbeChild(Child);

impl Drop for ProbeChild {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(self.0.id()) {
            // We spawned an isolated process group and still own its
            // unreaped leader, so this cannot signal a reused group ID.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const MODE: &str = "PECKBOARD_AGY_PROBE_FIXTURE";
    const CLOSE_MARKER: &str = "PECKBOARD_AGY_PROBE_CLOSE_MARKER";

    fn fixture(mode: &str) -> Command {
        #[allow(
            clippy::disallowed_methods,
            reason = "This test launches the current test binary as an ACP fixture."
        )]
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--ignored",
                "--exact",
                "probe::tests::acp_fixture",
                "--nocapture",
            ])
            .env(MODE, mode);
        command
    }

    #[test]
    fn opens_and_closes_an_isolated_session_to_discover_models() {
        let test_dir = tempfile::tempdir().unwrap();
        let close_marker = test_dir.path().join("closed");
        let mut command = fixture("catalog");
        command.env(CLOSE_MARKER, &close_marker);
        let session = run(|_| command, PROBE_TIMEOUT).expect("fixture advertises a catalog");
        assert_eq!(
            session["models"]["availableModels"][0]["modelId"],
            "fixture-model"
        );
        assert!(close_marker.is_file());
        let cwd = Path::new(session["probeCwd"].as_str().unwrap());
        assert!(
            cwd.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("peckboard-agy-")
        );
        assert!(!cwd.exists());
    }

    #[test]
    fn terminates_a_probe_that_never_answers() {
        let started = Instant::now();
        assert!(run(|_| fixture("stall"), Duration::from_millis(150)).is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    #[ignore = "subprocess for the native ACP probe tests"]
    fn acp_fixture() {
        let Ok(mode) = std::env::var(MODE) else {
            return;
        };
        let mut input = std::io::stdin().lock().lines();
        let mut output = std::io::stdout().lock();
        let next = |input: &mut std::io::Lines<_>| -> Value {
            serde_json::from_str(&input.next().unwrap().unwrap()).unwrap()
        };
        let mut reply = |request: &Value, result: Value| {
            // The test harness may have emitted the test name ahead of the first frame.
            writeln!(
                output,
                "\n{}",
                json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
            )
            .unwrap();
            output.flush().unwrap();
        };
        let init = next(&mut input);
        assert_eq!(init["method"], "initialize");
        if mode == "stall" {
            std::thread::sleep(Duration::from_secs(10));
            return;
        }
        reply(
            &init,
            json!({"protocolVersion": 1, "agentCapabilities": {"sessionCapabilities": {"close": {}}}}),
        );

        let open = next(&mut input);
        assert_eq!(open["method"], "session/new");
        let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(open["params"]["cwd"], json!(cwd));
        assert_eq!(open["params"]["mcpServers"], json!([]));
        reply(
            &open,
            json!({
                "sessionId": "scratch",
                "probeCwd": cwd,
                "models": {"availableModels": [{"modelId": "fixture-model", "name": "Fixture"}]}
            }),
        );

        let close = next(&mut input);
        assert_eq!(close["method"], "session/close");
        assert_eq!(close["params"]["sessionId"], "scratch");
        std::fs::write(std::env::var_os(CLOSE_MARKER).unwrap(), "").unwrap();
        reply(&close, json!({}));
    }
}

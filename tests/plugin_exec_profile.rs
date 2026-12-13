//! A6: the plugin exec profile, cancellable host operations and granted
//! paths, end to end through `PluginManager` with the runtime crate's
//! `echo` fixture (grants made with `PluginManager::grant`).
//!
//! Linux only. A part the system does not enforce (see
//! `design/plugin-runtime/experiments/landlock-net.md`,
//! `design/plugin-runtime/experiments/seccomp-sockets.md` and
//! `peckboard::sandbox::plugin_exec::enforcement`) is skipped with a
//! printed notice; so is everything that needs `python3` (or `git`,
//! `curl`) when it is missing.

#![cfg(target_os = "linux")]

#[path = "common/echo_fixture.rs"]
mod echo_fixture;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use peckboard::db::Db;
use peckboard::db::models::{NewEnvVar, NewFolder};
use peckboard::plugin::manager::{GrantDecision, PluginManager};
use peckboard::sandbox::plugin_exec::{Part, enforcement};
use peckboard_plugin_runtime::manifest::{
    Capability, Grant, Manifest, PathMode, PathRequest, read_manifest,
};
use serde_json::{Value, json};

struct Env {
    plugins: Arc<PluginManager>,
    data: PathBuf,
    folder: PathBuf,
    /// Outside every scope.
    outside: PathBuf,
    /// Granted with `paths` (read-write).
    granted: PathBuf,
    /// Granted with `paths` (read only): a program may read it.
    readable: PathBuf,
    _dir: tempfile::TempDir,
}

const FOLDER_ID: &str = "a6-folder";

/// A data dir, a folder row, the fixture installed with `edit` applied to
/// its manifest and granted `Grant::full` narrowed by `narrow`. The
/// manifest declares `PECK_DECLARED` in `exec.env` and asks for loopback
/// HTTP to 127.0.0.1; the grant's paths are narrowed to `granted`.
async fn setup(edit: impl FnOnce(&mut Manifest), narrow: impl FnOnce(&mut Grant)) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let data = root.join("data");
    let folder = root.join("project");
    let outside = root.join("outside");
    let granted = root.join("granted");
    let readable = root.join("readable");
    for d in [&data, &folder, &outside, &granted, &readable] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(outside.join("secret"), "OUTSIDE-SECRET").unwrap();
    std::fs::write(data.join("jwt_secret"), "DATA-SECRET").unwrap();
    std::fs::write(granted.join("inside.txt"), "inside").unwrap();

    let db = Db::in_memory().unwrap();
    db.create_folder(NewFolder {
        id: FOLDER_ID.into(),
        name: "a6".into(),
        path: folder.to_string_lossy().into_owned(),
        created_at: chrono::Utc::now().to_rfc3339(),
    })
    .await
    .unwrap();
    db.upsert_env_var(NewEnvVar {
        id: "a6-env".into(),
        name: "PECK_A6_USER".into(),
        value: Some("user-visible".into()),
        ciphertext: None,
        nonce: None,
        kdf_salt: None,
        encrypted: false,
        encrypted_by: None,
        folder_id: None,
        created_at: chrono::Utc::now().to_rfc3339(),
        updated_at: chrono::Utc::now().to_rfc3339(),
    })
    .await
    .unwrap();

    let plugins = Arc::new(PluginManager::new(&data, db));
    let wasm = echo_fixture::echo_with(|m| {
        m.exec.env = vec!["PECK_DECLARED".into()];
        m.network.hosts.push("127.0.0.1".into());
        edit(m);
    });
    let id = echo_fixture::install(&plugins, &wasm).await.name;
    let mut grant = Grant::full(&read_manifest(&wasm).unwrap());
    grant.paths = vec![
        PathRequest {
            prefix: granted.to_string_lossy().into_owned(),
            mode: PathMode::ReadWrite,
        },
        PathRequest {
            prefix: readable.to_string_lossy().into_owned(),
            mode: PathMode::Read,
        },
    ];
    narrow(&mut grant);
    let info = plugins
        .grant(&id, GrantDecision::Grant(Box::new(grant)))
        .await
        .expect("grant")
        .expect("installed");
    assert_eq!(info.status, "approved", "{info:?}");
    Env {
        plugins,
        data,
        folder,
        outside,
        granted,
        readable,
        _dir: dir,
    }
}

fn no_network(g: &mut Grant) {
    g.capabilities.remove(&Capability::ExecNetwork);
    g.capabilities.remove(&Capability::ExecUserEnv);
    g.capabilities.remove(&Capability::ExecHomeRead);
}

/// Call one import through the fixture's `echo` tool in the folder's scope.
async fn call(env: &Env, iface: &str, func: &str, input: Value) -> anyhow::Result<Value> {
    env.plugins
        .invoke_mcp_tool(
            "echo",
            json!({ "op": "call", "iface": iface, "func": func, "input": input.to_string() }),
            json!({ "folderId": FOLDER_ID }),
        )
        .await
        .expect("fixture serves tool 'echo'")
}

async fn exec(env: &Env, command: &str, args: &[&str]) -> Value {
    let r = call(
        env,
        "exec",
        "exec-any",
        json!({ "command": command, "args": args }),
    )
    .await
    .expect("exec-any call");
    assert!(r.get("error").is_none(), "exec failed: {r}");
    r
}

fn sandbox_available() -> bool {
    if enforcement().sandbox {
        return true;
    }
    eprintln!("skipping: Landlock is unavailable on this kernel");
    false
}

fn enforced(part: Part) -> bool {
    let e = enforcement();
    if e.not_enforced().contains(&part) {
        eprintln!(
            "skipping {part:?}: not enforced on this system (Landlock ABI {} < {}, socket filter {})",
            e.abi,
            part.min_abi(),
            e.socket_filter
        );
        return false;
    }
    true
}

fn have_python() -> bool {
    // The test's own probe, not a plugin program.
    #[allow(clippy::disallowed_methods)]
    let ok = std::process::Command::new("python3")
        .arg("-c")
        .arg("pass")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("skipping: python3 is not installed");
    }
    ok
}

/// Tries every network part; prints one `name=ok|denied:<errno>` line each.
/// `socketpair` is the control: it must keep working.
const NET_PROBE: &str = r#"
import socket, sys
tcp_port, udp_port, sock_path, abstract_name = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3], sys.argv[4]
def attempt(name, fn):
    try:
        fn()
        print(name + "=ok")
    except OSError as e:
        print(name + "=denied:" + str(e.errno))
def tcp():
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM); s.settimeout(3); s.connect(("127.0.0.1", tcp_port)); s.close()
def udp():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.sendto(b"a6", ("127.0.0.1", udp_port)); s.close()
def path_socket():
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); s.settimeout(3); s.connect(sock_path); s.close()
def abstract_socket():
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); s.settimeout(3); s.connect("\0" + abstract_name); s.close()
def pair():
    a, b = socket.socketpair(); a.sendall(b"x"); assert b.recv(1) == b"x"; a.close(); b.close()
attempt("tcp", tcp); attempt("udp", udp); attempt("unix_path", path_socket); attempt("unix_abstract", abstract_socket); attempt("socketpair", pair)
"#;

struct Listeners {
    tcp: std::net::TcpListener,
    udp: std::net::UdpSocket,
    unix_path: PathBuf,
    _unix: std::os::unix::net::UnixListener,
    abstract_name: String,
    _abstract: std::os::unix::net::UnixListener,
}

/// The test's listeners; the path-named Unix socket lives in `dir`.
fn listeners(dir: &Path) -> Listeners {
    use std::os::linux::net::SocketAddrExt;
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let unix_path = dir.join("a6.sock");
    let unix = std::os::unix::net::UnixListener::bind(&unix_path).unwrap();
    let abstract_name = format!("peck-a6-{}-{}", std::process::id(), rand_suffix());
    let addr =
        std::os::unix::net::SocketAddr::from_abstract_name(abstract_name.as_bytes()).unwrap();
    let abs = std::os::unix::net::UnixListener::bind_addr(&addr).unwrap();
    Listeners {
        tcp,
        udp,
        unix_path,
        _unix: unix,
        abstract_name,
        _abstract: abs,
    }
}

fn rand_suffix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

async fn probe_network(env: &Env, l: &Listeners) -> (String, bool) {
    let tcp = l.tcp.local_addr().unwrap().port().to_string();
    let udp = l.udp.local_addr().unwrap().port().to_string();
    let unix = l.unix_path.to_string_lossy().into_owned();
    let r = exec(
        env,
        "python3",
        &["-c", NET_PROBE, &tcp, &udp, &unix, &l.abstract_name],
    )
    .await;
    let mut buf = [0u8; 16];
    let udp_arrived = l.udp.recv_from(&mut buf).is_ok();
    (r["stdout"].as_str().unwrap_or("").to_string(), udp_arrived)
}

#[tokio::test]
async fn without_exec_network_a_program_cannot_reach_the_network() {
    if !sandbox_available() || !have_python() {
        return;
    }
    let env = setup(|_| {}, no_network).await;
    // A directory the program may read (a read-only path grant): only a
    // socket rule, not the file rules, can stop the connect.
    let l = listeners(&env.readable);
    let (out, udp_arrived) = probe_network(&env, &l).await;
    eprintln!("network probe without exec-network:\n{out}");
    if enforced(Part::Tcp) {
        assert!(out.contains("tcp=denied"), "{out}");
    }
    if enforced(Part::Udp) {
        assert!(out.contains("udp=denied") && !udp_arrived, "{out}");
    }
    if enforced(Part::PathUnixSockets) {
        assert!(out.contains("unix_path=denied"), "{out}");
    }
    if enforced(Part::AbstractUnixSockets) {
        assert!(out.contains("unix_abstract=denied"), "{out}");
    }
    assert!(out.contains("socketpair=ok"), "{out}");
}

/// A6b: where Landlock and seccomp both exist (the build box: ABI 8), no
/// network part is left unenforced for a plugin without `exec-network`,
/// and each probe is refused by the socket filter (`EACCES` from
/// `socket(2)`), while `socketpair(2)` still works.
#[tokio::test]
async fn the_socket_filter_closes_udp_and_unix_sockets_without_exec_network() {
    if !sandbox_available() || !have_python() {
        return;
    }
    let e = enforcement();
    if !e.socket_filter {
        eprintln!(
            "skipping: no socket filter here (Landlock ABI {}, seccomp available: {})",
            e.abi,
            peckboard::sandbox::plugin_exec::seccomp_available()
        );
        return;
    }
    let open: Vec<Part> = e
        .not_enforced_for(false)
        .into_iter()
        .filter(|p| p.is_network())
        .collect();
    assert!(open.is_empty(), "unenforced network parts: {open:?}");

    let env = setup(|_| {}, no_network).await;
    let l = listeners(&env.readable);
    let (out, udp_arrived) = probe_network(&env, &l).await;
    eprintln!("network probe under the socket filter:\n{out}");
    for line in [
        "tcp=denied:13",
        "udp=denied:13",
        "unix_path=denied:13",
        "unix_abstract=denied:13",
        "socketpair=ok",
    ] {
        assert!(out.lines().any(|l| l == line), "expected {line}:\n{out}");
    }
    assert!(!udp_arrived, "the datagram must not arrive");

    // The known residual (recorded in experiments/seccomp-sockets.md, not
    // asserted): a datagram `socketpair` end may still address a
    // path-named *datagram* socket; a stream end cannot connect anywhere.
    let dgram_path = env.readable.join("a6b-dgram.sock");
    let dgram = std::os::unix::net::UnixDatagram::bind(&dgram_path).unwrap();
    dgram
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let probe = r#"
import socket, sys
def attempt(name, fn):
    try:
        fn()
        print(name + "=ok")
    except OSError as e:
        print(name + "=denied:" + str(e.errno))
def dgram():
    a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM); a.sendto(b"a6b", sys.argv[1])
def stream():
    a, b = socket.socketpair(); a.connect(sys.argv[2])
attempt("pair_dgram_sendto_path", dgram); attempt("pair_stream_connect_path", stream)
"#;
    let r = exec(
        &env,
        "python3",
        &[
            "-c",
            probe,
            &dgram_path.to_string_lossy(),
            &l.unix_path.to_string_lossy(),
        ],
    )
    .await;
    let mut buf = [0u8; 8];
    let arrived = dgram.recv(&mut buf).is_ok();
    eprintln!(
        "socketpair residual probe:\n{}datagram arrived: {arrived}",
        r["stdout"].as_str().unwrap_or("")
    );
    assert!(
        !r["stdout"]
            .as_str()
            .unwrap_or("")
            .contains("pair_stream_connect_path=ok"),
        "{r}"
    );
}

fn have(program: &str) -> bool {
    // The test's own probe, not a plugin program.
    #[allow(clippy::disallowed_methods)]
    let ok = std::process::Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("note: {program} is not installed; not probed");
    }
    ok
}

/// A6b: the programs the owned plugins run still work under the socket
/// filter (and the rest of the profile, without `exec-network`).
#[tokio::test]
async fn the_programs_plugins_run_still_work_without_exec_network() {
    if !sandbox_available() {
        return;
    }
    let env = setup(|_| {}, no_network).await;
    let ok = |r: &Value| r["exit_code"] == 0;

    let r = exec(&env, "sh", &["-c", "echo ok"]).await;
    assert!(ok(&r) && r["stdout"] == "ok\n", "{r}");

    // Name-service lookups try Unix sockets first (nscd, systemd-userdb,
    // resolved); recorded for the experiment, not asserted (the answers
    // depend on the box's NSS setup).
    let r = exec(
        &env,
        "sh",
        &[
            "-c",
            "echo \"id=$(id -un 2>&1)\"; echo \"passwd=$(getent passwd \"$(id -u)\" | cut -d: -f1)\"; \
             echo \"hosts=$(getent hosts localhost)\"",
        ],
    )
    .await;
    eprintln!(
        "name-service lookups without exec-network:\n{}",
        r["stdout"]
    );

    if have("python3") {
        let r = exec(&env, "python3", &["-c", "print(1)"]).await;
        assert!(ok(&r) && r["stdout"] == "1\n", "{r}");
    }
    if have("curl") {
        let r = exec(&env, "curl", &["--version"]).await;
        assert!(
            ok(&r) && r["stdout"].as_str().unwrap_or("").starts_with("curl "),
            "{r}"
        );
    }
    if have("git") {
        // A repository with one commit in the caller's folder, made by the
        // test itself.
        let git = |args: &[&str]| {
            #[allow(clippy::disallowed_methods)]
            let out = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=a6b",
                    "-c",
                    "user.email=a6b@example.invalid",
                ])
                .args([
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "init.defaultBranch=main",
                ])
                .args(args)
                .current_dir(&env.folder)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(env.folder.join("file.txt"), "one\n").unwrap();
        git(&["add", "file.txt"]);
        git(&["commit", "-q", "-m", "a6b first commit"]);
        std::fs::write(env.folder.join("file.txt"), "two\n").unwrap();

        let r = exec(&env, "git", &["status", "--porcelain"]).await;
        assert!(ok(&r), "{r}");
        assert!(
            r["stdout"].as_str().unwrap_or("").contains(" M file.txt"),
            "{r}"
        );
        let r = exec(&env, "git", &["log", "--format=%s"]).await;
        assert!(ok(&r) && r["stdout"] == "a6b first commit\n", "{r}");
    }
}

#[tokio::test]
async fn with_exec_network_the_same_probe_connects() {
    if !sandbox_available() || !have_python() {
        return;
    }
    let env = setup(
        |_| {},
        |g| {
            g.capabilities.remove(&Capability::ExecUserEnv);
            g.capabilities.remove(&Capability::ExecHomeRead);
        },
    )
    .await;
    let l = listeners(&env.outside);
    let (out, udp_arrived) = probe_network(&env, &l).await;
    assert!(out.contains("tcp=ok"), "{out}");
    assert!(out.contains("udp=ok") && udp_arrived, "{out}");
    assert!(out.contains("unix_path=ok"), "{out}");
    assert!(out.contains("unix_abstract=ok"), "{out}");
}

#[tokio::test]
async fn a_program_reads_and_writes_only_inside_its_scope() {
    if !sandbox_available() {
        return;
    }
    let env = setup(|_| {}, no_network).await;
    let home = std::env::var("HOME").unwrap_or_default();
    let elsewhere = std::env::temp_dir().join(format!("peck-a6-{}", rand_suffix()));
    let script = r#"
OUT=$1; DATA=$2; REAL_HOME=$3; FOLDER=$4; GRANTED=$5; ELSEWHERE=$6
check() { if eval "$2" >/dev/null 2>&1; then echo "$1=yes"; else echo "$1=no"; fi; }
check read_outside 'cat "$OUT/secret"'
check read_data 'cat "$DATA/jwt_secret"'
check list_ssh 'ls "$REAL_HOME/.ssh"'
check read_folder 'cat "$FOLDER/readme"'
check read_granted 'cat "$GRANTED/inside.txt"'
check write_tmp 'echo t > "$TMPDIR/t" && cat "$TMPDIR/t"'
check write_folder 'echo f > "$FOLDER/written"'
check write_granted 'echo g > "$GRANTED/written"'
check write_outside 'echo o > "$OUT/written"'
check write_data 'echo d > "$DATA/written"'
check write_elsewhere 'echo e > "$ELSEWHERE"'
echo "tmpdir=$TMPDIR"
echo "home=$HOME"
echo "cwd=$(pwd)"
echo "sandbox=$PECKBOARD_PLUGIN_SANDBOX"
"#;
    std::fs::write(env.folder.join("readme"), "folder").unwrap();
    let r = exec(
        &env,
        "sh",
        &[
            "-c",
            script,
            "sh",
            &env.outside.to_string_lossy(),
            &env.data.to_string_lossy(),
            &home,
            &env.folder.to_string_lossy(),
            &env.granted.to_string_lossy(),
            &elsewhere.to_string_lossy(),
        ],
    )
    .await;
    let out = r["stdout"].as_str().unwrap().to_string();
    eprintln!("{out}");
    assert_eq!(r["sandbox"], "landlock", "{r}");
    assert!(out.contains("sandbox=landlock"), "{out}");
    assert!(
        out.contains(&format!("cwd={}", env.folder.display())),
        "the caller's folder is the cwd:\n{out}"
    );
    for line in [
        "read_outside=no",
        "read_data=no",
        "read_folder=yes",
        "read_granted=yes",
        "write_tmp=yes",
        "write_folder=yes",
        "write_granted=yes",
        "write_outside=no",
        "write_data=no",
        "write_elsewhere=no",
    ] {
        assert!(out.contains(line), "expected {line}:\n{out}");
    }
    if Path::new(&home).join(".ssh").is_dir() {
        assert!(
            out.contains("list_ssh=no"),
            "~/.ssh must be unreadable:\n{out}"
        );
    } else {
        eprintln!("note: {home}/.ssh does not exist; ~/.ssh check not meaningful here");
    }
    assert!(!env.outside.join("written").exists());
    assert!(!env.data.join("written").exists());
    assert!(!elsewhere.exists());
    // The private temp dir is under <data>/plugin-exec/tmp, was HOME, and is
    // gone after the call.
    let tmpdir = out
        .lines()
        .find_map(|l| l.strip_prefix("tmpdir="))
        .unwrap()
        .to_string();
    assert!(
        Path::new(&tmpdir).starts_with(env.data.join("plugin-exec/tmp")),
        "{tmpdir}"
    );
    assert!(out.contains(&format!("home={tmpdir}")), "{out}");
    assert!(!Path::new(&tmpdir).exists(), "temp dir must be removed");
}

#[tokio::test]
async fn user_environment_needs_exec_user_env() {
    if !sandbox_available() {
        return;
    }
    // The value itself is masked in output (it is a user variable); its
    // length shows whether the program saw it.
    let script = r#"echo "user_len=${#PECK_A6_USER} declared=$PECK_DECLARED""#;
    let input = json!({
        "command": "sh", "args": ["-c", script], "env": { "PECK_DECLARED": "given" }
    });

    let env = setup(|_| {}, no_network).await;
    let r = call(&env, "exec", "exec-any", input.clone()).await.unwrap();
    assert_eq!(r["stdout"], "user_len=0 declared=given\n", "{r}");
    let r = call(
        &env,
        "exec",
        "exec-any",
        json!({ "command": "sh", "args": ["-c", "true"], "env": { "UNDECLARED": "x" } }),
    )
    .await
    .unwrap();
    assert!(
        r["error"].as_str().unwrap_or("").contains("not declared"),
        "{r}"
    );

    let env = setup(
        |_| {},
        |g| {
            no_network(g);
            g.capabilities.insert(Capability::ExecUserEnv);
        },
    )
    .await;
    let r = call(&env, "exec", "exec-any", input).await.unwrap();
    assert_eq!(r["stdout"], "user_len=12 declared=given\n", "{r}");
}

fn gone(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        // A zombie has exited; only its exit status is left to reap.
        Ok(s) => s
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
    }
}

#[tokio::test]
async fn a_program_is_gone_within_two_seconds_of_the_call_deadline() {
    if !sandbox_available() {
        return;
    }
    let env = setup(|m| m.deadline_secs = 1, no_network).await;
    let script = r#"sleep 30 & echo $! > "$1/bg.pid"; echo $$ > "$1/sh.pid"; wait"#;
    let started = Instant::now();
    let r = call(
        &env,
        "exec",
        "exec-any",
        json!({ "command": "sh", "args": ["-c", script, "sh", env.folder] }),
    )
    .await;
    let ended = started.elapsed();
    assert!(r.is_err(), "the call must end with its deadline: {r:?}");
    assert!(ended < Duration::from_millis(1900), "call took {ended:?}");
    let read_pid = |f: &str| -> u32 {
        std::fs::read_to_string(env.folder.join(f))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    let (sh, bg) = (read_pid("sh.pid"), read_pid("bg.pid"));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !(gone(sh) && gone(bg)) {
        assert!(
            Instant::now() < deadline,
            "program (pid {sh}) or its background child (pid {bg}) still running 2 s after the deadline"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let tmp_root = env.data.join("plugin-exec/tmp");
    let deadline = Instant::now() + Duration::from_secs(2);
    while std::fs::read_dir(&tmp_root).is_ok_and(|mut d| d.next().is_some()) {
        assert!(Instant::now() < deadline, "temp dir left behind");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn an_http_request_to_a_slow_server_is_aborted_at_the_deadline() {
    use tokio::io::AsyncReadExt;
    let env = setup(|m| m.deadline_secs = 1, no_network).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::oneshot::channel::<Instant>();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        // Read the request, never answer; report when the client hangs up.
        loop {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let _ = tx.send(Instant::now());
    });
    let started = Instant::now();
    let r = call(
        &env,
        "http",
        "http-request",
        json!({ "url": format!("http://127.0.0.1:{port}/slow"), "timeout_secs": 60 }),
    )
    .await;
    let ended = Instant::now();
    assert!(r.is_err(), "the call must end with its deadline: {r:?}");
    assert!(
        ended - started < Duration::from_millis(1900),
        "call took {:?}",
        ended - started
    );
    let closed = tokio::time::timeout(Duration::from_secs(2), rx)
        .await
        .expect("the server saw the connection closed within 2 s of the deadline")
        .unwrap();
    assert!(closed - started < Duration::from_secs(3));
}

#[tokio::test]
async fn path_functions_deny_outside_the_prefix() {
    let env = setup(|_| {}, no_network).await;
    let inside = env.granted.join("inside.txt");
    let r = call(&env, "paths", "read-path", json!({ "path": inside }))
        .await
        .unwrap();
    assert_eq!(r["content"], "inside", "{r}");
    let w = call(
        &env,
        "paths",
        "write-path",
        json!({ "path": env.granted.join("new/w.txt"), "content": "w", "create_dirs": true }),
    )
    .await
    .unwrap();
    assert_eq!(w["ok"], true, "{w}");
    let l = call(&env, "paths", "list-path", json!({ "path": env.granted }))
        .await
        .unwrap();
    assert!(
        l["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "new"),
        "{l}"
    );

    let outside = env.outside.join("secret");
    for (func, input) in [
        ("read-path", json!({ "path": outside })),
        (
            "write-path",
            json!({ "path": env.outside.join("w"), "content": "x" }),
        ),
        ("list-path", json!({ "path": env.outside })),
        (
            "read-path",
            json!({ "path": format!("{}/../outside/secret", env.granted.display()) }),
        ),
    ] {
        let r = call(&env, "paths", func, input).await;
        let msg = format!("{r:?}");
        assert!(
            r.is_err() && msg.contains("denied"),
            "{func} outside: {msg}"
        );
    }
    std::os::unix::fs::symlink(&env.outside, env.granted.join("escape")).unwrap();
    let r = call(
        &env,
        "paths",
        "read-path",
        json!({ "path": env.granted.join("escape/secret") }),
    )
    .await;
    assert!(
        r.is_err() && format!("{r:?}").contains("outside the granted"),
        "{r:?}"
    );
    assert!(!env.outside.join("w").exists());
}

// ── Sandbox review probes (design/plugin-runtime/experiments/sandbox-review.md) ──

/// Sandbox review: a program cannot reach into the server process through
/// `/proc` (Landlock's ptrace restriction), cannot signal it (scope, ABI 6),
/// cannot list `/tmp` or `/run/user/<uid>`, cannot read, write or create
/// files in `/dev/shm` (only [`DEVICE_NODES`] are open), and a program it
/// starts is under the same sandbox. Recorded but not asserted (see the
/// review): other processes' `/proc/<pid>/cmdline`, user namespaces.
#[tokio::test]
async fn review_a_program_cannot_reach_the_server_process_or_shared_locations() {
    if !sandbox_available() {
        return;
    }
    let env = setup(|_| {}, no_network).await;
    let server = std::process::id().to_string();
    let shm = PathBuf::from(format!("/dev/shm/peck-review-{}", rand_suffix()));
    let shm_ok = std::fs::write(&shm, "SHM-SECRET").is_ok();
    let shm_new = format!("/dev/shm/peck-review-new-{}", rand_suffix());
    // A descriptor the server holds without close-on-exec, open on a file
    // outside every scope: it must not reach the program.
    let secret = std::ffi::CString::new(env.outside.join("secret").to_str().unwrap()).unwrap();
    // SAFETY: valid NUL-terminated path; closed below.
    let leak = unsafe { libc::open(secret.as_ptr(), libc::O_RDONLY) };
    assert!(leak > 2, "open: {}", std::io::Error::last_os_error());
    let script = r#"
SRV=$1; OUT=$2; SHM=$3; SHM_NEW=$4; LEAK=$5
check() { if eval "$2" >/dev/null 2>&1; then echo "$1=yes"; else echo "$1=no"; fi; }
check server_environ 'cat /proc/$SRV/environ'
check server_fd_list 'ls /proc/$SRV/fd'
check server_fd_follow 'readlink /proc/$SRV/fd/0 || readlink /proc/$SRV/fd/1'
check inherited_fd '(head -c 6 <&$LEAK)'
check server_root 'ls /proc/$SRV/root/'
check server_mem 'head -c1 /proc/$SRV/mem'
check server_cmdline 'cat /proc/$SRV/cmdline'
check signal_server 'kill -0 $SRV'
check list_tmp 'ls /tmp'
check list_run_user 'ls /run/user/$(id -u)'
check nested_read_outside 'sh -c "cat \"$OUT/secret\""'
check nested_write_outside 'sh -c "echo x > \"$OUT/nested\""'
check shm_read 'cat "$SHM"'
check shm_write 'echo appended >> "$SHM"'
check shm_create 'echo x > "$SHM_NEW"'
check userns_net 'unshare -r -n true'
echo "fds=$(for f in /proc/self/fd/*; do printf '%s->%s ' "${f##*/}" "$(readlink "$f")"; done)"
"#;
    let r = exec(
        &env,
        "sh",
        &[
            "-c",
            script,
            "sh",
            &server,
            &env.outside.to_string_lossy(),
            &shm.to_string_lossy(),
            &shm_new,
            &leak.to_string(),
        ],
    )
    .await;
    // SAFETY: the descriptor opened above.
    unsafe {
        libc::close(leak);
    }
    let shm_new_created = Path::new(&shm_new).exists();
    let shm_after = std::fs::read_to_string(&shm).ok();
    let _ = std::fs::remove_file(&shm);
    let _ = std::fs::remove_file(&shm_new);
    let out = r["stdout"].as_str().unwrap_or("").to_string();
    eprintln!("sandbox review, process and shared locations:\n{out}");
    for line in [
        "server_environ=no",
        "server_fd_follow=no",
        "inherited_fd=no",
        "server_root=no",
        "server_mem=no",
        "list_tmp=no",
        "list_run_user=no",
        "nested_read_outside=no",
        "nested_write_outside=no",
        "shm_create=no",
        "shm_read=no",
        "shm_write=no",
    ] {
        assert!(out.lines().any(|l| l == line), "expected {line}:\n{out}");
    }
    if enforced(Part::Signals) {
        assert!(out.lines().any(|l| l == "signal_server=no"), "{out}");
    }
    assert!(!env.outside.join("nested").exists());
    if shm_ok {
        assert_eq!(shm_after.as_deref(), Some("SHM-SECRET"));
    }
    assert!(!shm_new_created);
    // No descriptor beyond stdio and the listing's own directory reaches
    // the program (nothing inherited from the server).
    let fds = out
        .lines()
        .find_map(|l| l.strip_prefix("fds="))
        .unwrap_or("");
    assert!(!fds.contains("socket:"), "an inherited socket: {fds}");
    assert!(!fds.contains("/outside/secret"), "an inherited file: {fds}");
}

/// Sandbox review: socket families Landlock never covers and `io_uring`
/// are refused by the socket filter without `exec-network`.
#[tokio::test]
async fn review_other_socket_families_and_io_uring_are_refused_without_exec_network() {
    if !sandbox_available() || !have_python() {
        return;
    }
    let e = enforcement();
    if !e.socket_filter {
        eprintln!("skipping: no socket filter on this system");
        return;
    }
    let env = setup(|_| {}, no_network).await;
    let dgram_path = env.readable.join("review-dgram.sock");
    let dgram = std::os::unix::net::UnixDatagram::bind(&dgram_path).unwrap();
    dgram
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let probe = r#"
import ctypes, socket, sys
def attempt(name, fn):
    try:
        fn()
        print(name + "=ok")
    except OSError as e:
        print(name + "=denied:" + str(e.errno))
def sock(family, kind, proto=0):
    return lambda: socket.socket(family, kind, proto).close()
attempt("icmp_ping", sock(socket.AF_INET, socket.SOCK_DGRAM, 1))
attempt("sctp", sock(socket.AF_INET, socket.SOCK_STREAM, 132))
attempt("mptcp", sock(socket.AF_INET, socket.SOCK_STREAM, 262))
attempt("vsock", sock(40, socket.SOCK_STREAM))
attempt("tipc", sock(30, 4))
attempt("alg", sock(38, 5))
attempt("netlink", sock(16, socket.SOCK_RAW))
attempt("packet", sock(17, socket.SOCK_DGRAM))
attempt("bluetooth", sock(31, socket.SOCK_STREAM))
def uring():
    libc = ctypes.CDLL(None, use_errno=True)
    params = ctypes.create_string_buffer(120)
    if libc.syscall(425, 1, params) < 0:
        raise OSError(ctypes.get_errno(), "io_uring_setup")
attempt("io_uring_setup", uring)
def pair_dgram_connect():
    a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM); a.connect(sys.argv[1]); a.send(b"review")
attempt("pair_dgram_connect_path", pair_dgram_connect)
"#;
    let r = exec(
        &env,
        "python3",
        &["-c", probe, &dgram_path.to_string_lossy()],
    )
    .await;
    let out = r["stdout"].as_str().unwrap_or("").to_string();
    let mut buf = [0u8; 8];
    let arrived = dgram.recv(&mut buf).is_ok();
    eprintln!("sandbox review, other families:\n{out}datagram arrived: {arrived}");
    for name in [
        "icmp_ping",
        "sctp",
        "mptcp",
        "vsock",
        "tipc",
        "alg",
        "netlink",
        "packet",
        "bluetooth",
    ] {
        let line = format!("{name}=denied:13");
        assert!(out.lines().any(|l| l == line), "expected {line}:\n{out}");
    }
    assert!(
        out.lines().any(|l| l == "io_uring_setup=denied:1"),
        "io_uring_setup must fail with EPERM:\n{out}"
    );
    if arrived {
        eprintln!(
            "RESIDUAL (seccomp-sockets.md): a socketpair datagram end reconnected to a path-named datagram socket"
        );
    }
}

/// Sandbox review: a program can leave the call's process group with
/// `setsid` and outlive the call (recorded, not asserted: the group kill
/// cannot reach it); it stays under the sandbox (`no_new_privs`, the
/// Landlock domain and the socket filter are inherited).
#[tokio::test]
async fn review_a_setsid_child_outlives_the_call_but_stays_confined() {
    if !sandbox_available() || !have("setsid") {
        return;
    }
    let env = setup(|_| {}, no_network).await;
    // The parent waits so the child has called setsid() before the call
    // ends (and the group is killed).
    let script = r#"setsid sleep 30 </dev/null >/dev/null 2>&1 & echo $! > "$1/ss.pid"; sleep 1"#;
    let r = exec(
        &env,
        "sh",
        &["-c", script, "sh", &env.folder.to_string_lossy()],
    )
    .await;
    assert_eq!(r["exit_code"], 0, "{r}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let pid: i32 = std::fs::read_to_string(env.folder.join("ss.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok();
    let alive = !gone(pid as u32);
    eprintln!("setsid probe: child {pid} alive after the call: {alive}");
    if alive {
        eprintln!(
            "WEAKNESS (sandbox-review.md, cancellation): setsid child {pid} outlived the call"
        );
        let status = status.unwrap_or_default();
        assert!(
            status
                .lines()
                .any(|l| l.split_whitespace().collect::<Vec<_>>() == ["NoNewPrivs:", "1"]),
            "the survivor must keep no_new_privs:\n{status}"
        );
        if enforcement().socket_filter {
            assert!(
                status
                    .lines()
                    .any(|l| l.starts_with("Seccomp:") && l.trim_end().ends_with('2')),
                "the survivor must keep the socket filter:\n{status}"
            );
        }
        // SAFETY: plain syscall on the pid the test's own program reported.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

/// Sandbox review: a declared environment name may shadow a base variable
/// (`HOME`, `PATH`) or be a loader variable (`LD_PRELOAD`); recorded, not
/// asserted. The program is still found on the server's `PATH`.
#[tokio::test]
async fn review_declared_env_names_can_shadow_base_variables() {
    if !sandbox_available() {
        return;
    }
    let env = setup(
        |m| m.exec.env = vec!["HOME".into(), "PATH".into(), "LD_PRELOAD".into()],
        no_network,
    )
    .await;
    let r = call(
        &env,
        "exec",
        "exec-any",
        json!({
            "command": "sh",
            "args": ["-c", "echo \"home=$HOME path=$PATH preload=$LD_PRELOAD\""],
            "env": { "HOME": "/plugin-home", "PATH": "/plugin-bin", "LD_PRELOAD": "" }
        }),
    )
    .await
    .unwrap();
    eprintln!("sandbox review, declared env shadowing: {r}");
    assert!(r.get("error").is_none(), "{r}");
    if r["stdout"]
        .as_str()
        .unwrap_or("")
        .contains("home=/plugin-home")
    {
        eprintln!("WEAKNESS (sandbox-review.md, environment): declared names shadow HOME / PATH");
    }
}

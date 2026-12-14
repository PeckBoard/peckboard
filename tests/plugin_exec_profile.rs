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
use peckboard::db::models::{NewEnvVar, NewFolder, NewSession, NewUser};
use peckboard::plugin::manager::{GrantDecision, PluginManager};
use peckboard::sandbox::plugin_exec::{Part, enforcement};
use peckboard_plugin_runtime::manifest::{
    Capability, Grant, Manifest, PathMode, PathRequest, read_manifest,
};
use serde_json::{Value, json};

struct Env {
    plugins: Arc<PluginManager>,
    /// The installed fixture's plugin id.
    id: String,
    data: PathBuf,
    folder: PathBuf,
    /// Outside every scope.
    outside: PathBuf,
    /// Granted with `paths` (read-write).
    granted: PathBuf,
    /// Granted with `paths` (read only): a program may read it.
    readable: PathBuf,
    /// The server database (folder rows).
    db: Db,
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

    let plugins = Arc::new(PluginManager::new(&data, db.clone()));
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
        id,
        data,
        folder,
        outside,
        granted,
        readable,
        db,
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
    call_in(env, json!({ "folderId": FOLDER_ID }), iface, func, input).await
}

/// Call one import through the fixture's `echo` tool with MCP context `ctx`.
async fn call_in(
    env: &Env,
    ctx: Value,
    iface: &str,
    func: &str,
    input: Value,
) -> anyhow::Result<Value> {
    env.plugins
        .invoke_mcp_tool(
            "echo",
            json!({ "op": "call", "iface": iface, "func": func, "input": input.to_string() }),
            ctx,
        )
        .await
        .expect("fixture serves tool 'echo'")
}

/// A chat session `id` in the test folder owned by `owner`; the owner's
/// user row is created only when `with_user`.
async fn seed_session(env: &Env, id: &str, owner: &str, with_user: bool) {
    let ts = chrono::Utc::now().to_rfc3339();
    if with_user {
        env.db
            .create_user(NewUser {
                id: owner.into(),
                username: owner.into(),
                email: None,
                password_hash: "h".into(),
                role: "user".into(),
                created_at: ts.clone(),
                updated_at: ts.clone(),
            })
            .await
            .unwrap();
    }
    env.db
        .create_session(NewSession {
            id: id.into(),
            name: id.into(),
            folder_id: FOLDER_ID.into(),
            created_at: ts.clone(),
            last_activity: ts,
            user_id: Some(owner.into()),
            ..Default::default()
        })
        .await
        .unwrap();
}

/// The MCP context of a call from session `id` (what `routes/mcp.rs` sends).
fn session_ctx(id: &str) -> Value {
    json!({ "sessionId": id, "folderId": FOLDER_ID })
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
    let _serial = serial();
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
    let _serial = serial();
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
    let _serial = serial();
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
    let _serial = serial();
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
    let _serial = serial();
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

/// A13 follow-up, could-not-check item: a sandboxed program cannot
/// hard-link a file of the data directory into its private temp directory
/// (which lies inside the data directory and is writable), nor into a
/// granted or folder path: the data directory is outside its Landlock
/// scope, so a write through such a link (which no prefix check would
/// see) cannot happen.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // `serial()` is held for the whole test on purpose
async fn a_program_cannot_hard_link_a_data_dir_file_anywhere() {
    let _serial = serial();
    if !sandbox_available() {
        return;
    }
    let env = setup(|_| {}, no_network).await;
    std::fs::write(env.data.join("peckboard.db"), "DB").unwrap();
    let script = r#"
DATA=$1; GRANTED=$2; FOLDER=$3
check() { if eval "$2" >/dev/null 2>&1; then echo "$1=yes"; else echo "$1=no"; fi; }
check link_tmp 'ln "$DATA/peckboard.db" "$TMPDIR/db-link"'
check link_tmp_secret 'ln "$DATA/jwt_secret" "$TMPDIR/jwt-link"'
check link_granted 'ln "$DATA/peckboard.db" "$GRANTED/db-link"'
check link_folder 'ln "$DATA/peckboard.db" "$FOLDER/db-link"'
# Only a write through an existing link counts (`>>` alone would create a
# fresh, unrelated file when the link was refused).
check write_through 'test -e "$TMPDIR/db-link" && echo pwned >> "$TMPDIR/db-link"'
check tmp_works 'echo t > "$TMPDIR/t" && ln "$TMPDIR/t" "$TMPDIR/t2"'
"#;
    let r = exec(
        &env,
        "sh",
        &[
            "-c",
            script,
            "sh",
            &env.data.to_string_lossy(),
            &env.granted.to_string_lossy(),
            &env.folder.to_string_lossy(),
        ],
    )
    .await;
    let out = r["stdout"].as_str().unwrap().to_string();
    eprintln!("{out}");
    assert_eq!(r["sandbox"], "landlock", "{r}");
    for line in [
        "link_tmp=no",
        "link_tmp_secret=no",
        "link_granted=no",
        "link_folder=no",
        "write_through=no",
        // Links inside the program's own temp directory still work: the
        // refusal is about the data directory, not about links.
        "tmp_works=yes",
    ] {
        assert!(out.contains(line), "expected {line}:\n{out}");
    }
    assert!(!env.granted.join("db-link").exists());
    assert!(!env.folder.join("db-link").exists());
    assert_eq!(
        std::fs::read_to_string(env.data.join("peckboard.db")).unwrap(),
        "DB"
    );
    let md = std::fs::metadata(env.data.join("peckboard.db")).unwrap();
    assert_eq!(std::os::unix::fs::MetadataExt::nlink(&md), 1);
}

#[tokio::test]
async fn user_environment_needs_exec_user_env() {
    let _serial = serial();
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
    let _serial = serial();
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
    let _serial = serial();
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
    let _serial = serial();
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
    let _serial = serial();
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
/// are refused by the socket filter without `exec-network`; so are
/// `socketpair`s other than `AF_UNIX` stream / seqpacket (finding 10,
/// A6c): a datagram end could reach `/dev/log` or any path-named datagram
/// socket the program can name.
#[tokio::test]
async fn review_other_socket_families_and_io_uring_are_refused_without_exec_network() {
    let _serial = serial();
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
def pair(kind):
    def f():
        a, b = socket.socketpair(socket.AF_UNIX, kind); a.close(); b.close()
    return f
attempt("pair_stream", pair(socket.SOCK_STREAM))
attempt("pair_seqpacket", pair(socket.SOCK_SEQPACKET))
attempt("pair_dgram", pair(socket.SOCK_DGRAM))
attempt("pair_raw", pair(socket.SOCK_RAW))
def pair_dgram_connect():
    a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM); a.connect(sys.argv[1]); a.send(b"review")
attempt("pair_dgram_connect_path", pair_dgram_connect)
import os
if os.path.exists("/dev/log"):
    def devlog():
        a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM); a.connect("/dev/log"); a.send(b"<13>peck-a6c probe")
    attempt("devlog", devlog)
else:
    print("devlog=absent")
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
        "pair_dgram",
        "pair_raw",
        "pair_dgram_connect_path",
    ] {
        let line = format!("{name}=denied:13");
        assert!(out.lines().any(|l| l == line), "expected {line}:\n{out}");
    }
    for line in [
        "pair_stream=ok",
        "pair_seqpacket=ok",
        "io_uring_setup=denied:1",
    ] {
        assert!(out.lines().any(|l| l == line), "expected {line}:\n{out}");
    }
    assert!(
        out.lines()
            .any(|l| l == "devlog=denied:13" || l == "devlog=absent"),
        "/dev/log must not be reachable:\n{out}"
    );
    assert!(!arrived, "no datagram may reach a path-named socket");
}

/// Finding 6 (A6c): a program cannot leave the call's process group:
/// `setsid` and `setpgid` fail with `EPERM`, with and without
/// `exec-network` (the process rules are their own small filter then), and
/// a child that tried and sleeps on is gone within 2 s of the deadline.
#[tokio::test]
async fn a_setsid_child_is_refused_and_gone_within_two_seconds_of_the_deadline() {
    let _serial = serial();
    if !sandbox_available() || !have_python() {
        return;
    }
    if !enforcement().process_filter {
        eprintln!("skipping: no seccomp filter on this system");
        return;
    }
    let probe = r#"
import os, sys, time
if os.fork() == 0:
    res = []
    for name, fn in (("setsid", os.setsid), ("setpgid", lambda: os.setpgid(0, 0))):
        try:
            fn()
            res.append(name + "=ok")
        except OSError as e:
            res.append(name + "=denied:" + str(e.errno))
    with open(sys.argv[1] + "/child.txt", "w") as f:
        f.write(" ".join(res) + " pid=" + str(os.getpid()))
    time.sleep(30)
    os._exit(0)
time.sleep(30)
"#;
    for network in [false, true] {
        let env = setup(
            |m| m.deadline_secs = 1,
            |g| {
                no_network(g);
                if network {
                    g.capabilities.insert(Capability::ExecNetwork);
                }
            },
        )
        .await;
        let r = call(
            &env,
            "exec",
            "exec-any",
            json!({ "command": "python3", "args": ["-c", probe, env.folder] }),
        )
        .await;
        assert!(r.is_err(), "the call must end with its deadline: {r:?}");
        let text = std::fs::read_to_string(env.folder.join("child.txt"))
            .unwrap_or_else(|e| panic!("network={network}: the child wrote nothing: {e}"));
        eprintln!("setsid probe (network={network}): {text}");
        assert!(
            text.starts_with("setsid=denied:1 setpgid=denied:1 "),
            "network={network}: {text}"
        );
        let pid: u32 = text.rsplit_once("pid=").unwrap().1.trim().parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !gone(pid) {
            if Instant::now() >= deadline {
                // SAFETY: plain syscall on the pid the test's own program reported.
                unsafe {
                    libc::kill(pid as i32, libc::SIGKILL);
                }
                panic!("network={network}: child {pid} still running 2 s after the deadline");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// The audit entries of `env`'s plugin refused so far.
async fn denials(env: &Env) -> Vec<peckboard::db::models::PluginAuditRow> {
    env.plugins
        .audit_log(&env.id, None, Some("denied"), 200)
        .await
        .unwrap()
}

/// Finding 7 (A6c): a program gets only the base set, the plugin's own
/// name=value pairs and (with `exec-user-env`) the user's variables: a
/// declared name never receives the server's value, and names on the
/// deny-list are refused (error, audit entry, program not started) even
/// when declared.
#[tokio::test]
async fn plugin_env_names_never_get_server_values_and_denied_names_are_refused() {
    let _serial = serial();
    if !sandbox_available() {
        return;
    }
    // SAFETY: a name only this test uses, set before its programs start.
    unsafe {
        std::env::set_var("PECK_A6C_SERVER_ONLY", "server-secret");
    }
    let env = setup(
        |m| {
            m.exec.env = vec![
                "PECK_DECLARED".into(),
                "PECK_A6C_SERVER_ONLY".into(),
                "HOME".into(),
                "LD_PRELOAD".into(),
            ]
        },
        no_network,
    )
    .await;
    let script = r#"echo "server=${PECK_A6C_SERVER_ONLY:-unset} home_is_tmp=$([ "$HOME" = "$TMPDIR" ] && echo yes)""#;
    let r = exec(&env, "sh", &["-c", script]).await;
    assert_eq!(r["stdout"], "server=unset home_is_tmp=yes\n", "{r}");
    let r = call(
        &env,
        "exec",
        "exec-any",
        json!({
            "command": "sh", "args": ["-c", script],
            "env": { "PECK_A6C_SERVER_ONLY": "plugin-value" }
        }),
    )
    .await
    .unwrap();
    assert_eq!(r["stdout"], "server=plugin-value home_is_tmp=yes\n", "{r}");

    // Declared or not, deny-listed names are refused before anything runs.
    let refused = [
        "HOME",
        "LD_PRELOAD",
        "http_proxy",
        "GIT_SSH_COMMAND",
        "PYTHONPATH",
        "PECKBOARD_PLUGIN_SANDBOX",
    ];
    for (i, name) in refused.iter().enumerate() {
        let marker = env.folder.join(format!("started-{i}"));
        let mut vars = serde_json::Map::new();
        vars.insert(name.to_string(), json!("x"));
        let r = call(
            &env,
            "exec",
            "exec-any",
            json!({
                "command": "sh", "args": ["-c", "touch \"$1\"", "sh", marker],
                "env": vars
            }),
        )
        .await
        .unwrap();
        let err = r["error"].as_str().unwrap_or("");
        assert!(err.contains("cannot be set by a plugin"), "{name}: {r}");
        assert!(err.contains(name), "{name}: {r}");
        assert!(!marker.exists(), "{name}: the program must not start");
    }
    let rows = denials(&env).await;
    for name in refused {
        assert!(
            rows.iter().any(|row| row.import == "exec#exec-any"
                && row.detail.contains(name)
                && row.detail.contains("cannot be set")),
            "no audit entry for {name}: {rows:?}"
        );
    }
    // SAFETY: as above.
    unsafe {
        std::env::remove_var("PECK_A6C_SERVER_ONLY");
    }
}

/// Serializes the tests of this file: several change process-wide state
/// (`HOME`, other environment variables) that the server reads while
/// another test's program starts. Taken first by every test, so the file
/// is correct under the default parallel test runner too.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Restores the server's `HOME` when dropped.
struct HomeGuard(Option<std::ffi::OsString>);

impl HomeGuard {
    fn set(to: &Path) -> HomeGuard {
        let old = std::env::var_os("HOME");
        // SAFETY: the calling test holds `serial()`, so no other test of
        // this file runs; restored on drop.
        unsafe {
            std::env::set_var("HOME", to);
        }
        HomeGuard(old)
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe {
            match &self.0 {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
        }
    }
}

/// Finding 8 (A6c): a caller's folder or write grant that is `/`, the home
/// directory or an ancestor of it is refused (error naming it, audit
/// entry, program not started) unless the grant allows unsandboxed
/// programs.
#[tokio::test]
async fn a_folder_or_write_grant_at_or_above_home_is_refused_and_audited() {
    let _serial = serial();
    if !sandbox_available() {
        return;
    }
    let script = r#"touch "$1/ran"; echo ran"#;

    // A write grant on `/`.
    let env = setup(
        |_| {},
        |g| {
            no_network(g);
            g.paths.push(PathRequest {
                prefix: "/".into(),
                mode: PathMode::ReadWrite,
            });
        },
    )
    .await;
    let input = json!({ "command": "sh", "args": ["-c", script, "sh", env.folder] });
    let r = call(&env, "exec", "exec-any", input.clone()).await.unwrap();
    let err = r["error"].as_str().unwrap_or("");
    assert!(
        err.contains("refused") && err.contains("write path '/'"),
        "{r}"
    );
    assert!(!env.folder.join("ran").exists());
    assert!(
        denials(&env)
            .await
            .iter()
            .any(|row| row.detail.contains("root of the filesystem")),
        "no audit entry for '/'"
    );

    // The caller's folder is the home directory, then an ancestor of it.
    let env = setup(|_| {}, no_network).await;
    let input = json!({ "command": "sh", "args": ["-c", script, "sh", env.folder] });
    let below = env.folder.join("user");
    std::fs::create_dir_all(&below).unwrap();
    for (home, reason) in [
        (env.folder.clone(), "your home directory"),
        (below, "contains your home directory"),
    ] {
        let _home = HomeGuard::set(&home);
        let r = call(&env, "exec", "exec-any", input.clone()).await.unwrap();
        let err = r["error"].as_str().unwrap_or("");
        assert!(
            err.contains("refused")
                && err.contains(reason)
                && err.contains(&env.folder.display().to_string()),
            "{r}"
        );
        assert!(!env.folder.join("ran").exists());
        assert!(
            denials(&env)
                .await
                .iter()
                .any(|row| row.detail.contains(reason)),
            "no audit entry for {reason}"
        );
    }

    // The operator's "allow unsandboxed" bit lifts the refusal.
    let env = setup(
        |_| {},
        |g| {
            no_network(g);
            g.allow_unsandboxed = true;
        },
    )
    .await;
    let _home = HomeGuard::set(&env.folder);
    let r = exec(
        &env,
        "sh",
        &["-c", script, "sh", &env.folder.to_string_lossy()],
    )
    .await;
    assert_eq!(r["stdout"], "ran\n", "{r}");
}

/// Finding 13 (A6c): where Landlock has `IOCTL_DEV` (ABI 5), `ioctl` on a
/// device the program opens is refused; reading it still works.
#[tokio::test]
async fn device_ioctls_are_refused_where_landlock_handles_them() {
    let _serial = serial();
    if !sandbox_available() || !have_python() {
        return;
    }
    let e = enforcement();
    if e.abi < 5 {
        eprintln!("skipping: Landlock ABI {} has no IOCTL_DEV", e.abi);
        return;
    }
    let env = setup(|_| {}, no_network).await;
    let probe = r#"
import fcntl, termios
try:
    with open("/dev/null", "rb") as f:
        fcntl.ioctl(f, termios.TCGETS, bytes(64))
    print("ioctl=ok")
except OSError as e:
    print("ioctl=denied:" + str(e.errno))
with open("/dev/null", "rb") as f:
    print("read=" + str(len(f.read())))
"#;
    let r = exec(&env, "python3", &["-c", probe]).await;
    assert_eq!(r["stdout"], "ioctl=denied:13\nread=0\n", "{r}");
}

/// A10 item 2: `exec-real-home` sets `HOME` to the user's home directory
/// without widening reads: a granted `~/.local/share/<app>` is readable,
/// `~/.ssh`, `~/.aws` and the rest of the home directory are not. Without
/// the grant the reply names the left-out permission.
#[tokio::test]
async fn exec_real_home_sets_home_but_reads_stay_limited_to_granted_paths() {
    let _serial = serial();
    if !sandbox_available() {
        return;
    }
    let fake = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(fake.path()).unwrap().join("user");
    for d in [".ssh", ".aws", ".local/share/app"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    std::fs::write(home.join(".ssh/id_ed25519"), "SSH-KEY").unwrap();
    std::fs::write(home.join(".aws/credentials"), "AWS-KEY").unwrap();
    std::fs::write(home.join(".local/share/app/data"), "app-data").unwrap();
    std::fs::write(home.join("notes.txt"), "notes").unwrap();
    let _home = HomeGuard::set(&home);

    let script = r#"
check() { if eval "$2" >/dev/null 2>&1; then echo "$1=yes"; else echo "$1=no"; fi; }
echo "home=$HOME"
check read_app 'cat "$HOME/.local/share/app/data"'
check list_ssh 'ls "$HOME/.ssh"'
check read_ssh 'cat "$HOME/.ssh/id_ed25519"'
check read_aws 'cat "$HOME/.aws/credentials"'
check read_notes 'cat "$HOME/notes.txt"'
check list_home 'ls "$HOME"'
"#;
    let env = setup(
        |m| {
            m.capabilities.insert(Capability::ExecRealHome);
        },
        |g| {
            no_network(g);
            g.paths.push(PathRequest {
                prefix: "~/.local/share/app".into(),
                mode: PathMode::Read,
            });
        },
    )
    .await;
    let r = exec(&env, "sh", &["-c", script]).await;
    let out = r["stdout"].as_str().unwrap().to_string();
    assert!(out.contains(&format!("home={}\n", home.display())), "{out}");
    for line in [
        "read_app=yes",
        "list_ssh=no",
        "read_ssh=no",
        "read_aws=no",
        "read_notes=no",
        "list_home=no",
    ] {
        assert!(out.contains(line), "expected {line}:\n{out}");
    }
    assert!(
        !r["not_granted"].to_string().contains("exec-real-home"),
        "{r}"
    );

    // Requested but not granted: HOME is the temp directory, and the reply
    // names the permission.
    let env = setup(
        |m| {
            m.capabilities.insert(Capability::ExecRealHome);
        },
        |g| {
            no_network(g);
            g.capabilities.remove(&Capability::ExecRealHome);
        },
    )
    .await;
    let r = exec(
        &env,
        "sh",
        &["-c", r#"[ "$HOME" = "$TMPDIR" ] && echo tmp"#],
    )
    .await;
    assert_eq!(r["stdout"], "tmp\n", "{r}");
    let missing = r["not_granted"].to_string();
    assert!(missing.contains("not granted: exec-real-home"), "{r}");
    assert!(missing.contains("not granted: exec-network"), "{r}");
}

/// A10 item 3: a program may run in a directory inside a granted path
/// (read-only or read-write as granted); outside one it is refused, and
/// the home directory stays refused even when a path grant covers it.
#[tokio::test]
async fn a_program_runs_in_a_working_directory_inside_a_granted_path() {
    let _serial = serial();
    if !sandbox_available() {
        return;
    }
    let env = setup(|_| {}, no_network).await;
    let ro = env.readable.join("repo");
    let rw = env.granted.join("work");
    std::fs::create_dir_all(&ro).unwrap();
    std::fs::create_dir_all(&rw).unwrap();
    let script =
        r#"pwd; if echo x > here 2>/dev/null; then echo write=yes; else echo write=no; fi"#;
    let run = |cwd: &Path| json!({ "command": "sh", "args": ["-c", script], "cwd": cwd.to_string_lossy() });
    let r = call(&env, "exec", "exec-any", run(&ro)).await.unwrap();
    assert_eq!(
        r["stdout"],
        format!("{}\nwrite=no\n", ro.display()),
        "read-only grant: {r}"
    );
    let r = call(&env, "exec", "exec-any", run(&rw)).await.unwrap();
    assert_eq!(
        r["stdout"],
        format!("{}\nwrite=yes\n", rw.display()),
        "read-write grant: {r}"
    );
    assert!(rw.join("here").exists());

    // Outside every granted path: refused by the guard, nothing runs.
    let r = call(&env, "exec", "exec-any", run(&env.outside)).await;
    let msg = format!("{r:?}");
    assert!(
        r.is_err() && msg.contains("denied") && msg.contains("working directory"),
        "{msg}"
    );
    assert!(!env.outside.join("here").exists());

    // A path grant that covers the home directory does not make the home
    // directory (or `/`) a working directory.
    let fake = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(fake.path()).unwrap().join("user");
    std::fs::create_dir_all(&home).unwrap();
    let _home = HomeGuard::set(&home);
    let env = setup(
        |m| {
            m.paths = vec![PathRequest {
                prefix: "/".into(),
                mode: PathMode::Read,
            }];
        },
        |g| {
            no_network(g);
            g.paths = vec![PathRequest {
                prefix: "/".into(),
                mode: PathMode::Read,
            }];
        },
    )
    .await;
    for dir in [home.as_path(), Path::new("/")] {
        let r = call(&env, "exec", "exec-any", run(dir)).await.unwrap();
        let err = r["error"].as_str().unwrap_or("");
        assert!(
            err.contains("the working directory") && err.contains("refused"),
            "{}: {r}",
            dir.display()
        );
    }
    assert!(!home.join("here").exists());
}

/// A10 item 6: a secret passed as an in-memory file reaches the program
/// through a 0600 file in its temp directory; it is not in the child's
/// `/proc/<pid>/cmdline`, not in the audit table, and the file is gone after
/// the call.
#[tokio::test]
async fn a_secret_passed_as_a_file_stays_out_of_argv_and_the_audit_log() {
    let _serial = serial();
    if !sandbox_available() {
        return;
    }
    let env = setup(|_| {}, no_network).await;
    let secret = "pb-secret-7f3a9c1e";
    let script =
        r#"cat "$1"; printf '\n'; tr '\000' ' ' < /proc/$$/cmdline; printf '\n'; stat -c %a "$1""#;
    let r = call(
        &env,
        "exec",
        "exec-any",
        json!({
            "command": "sh",
            "args": ["-c", script, "sh", "{{file:token}}"],
            "files": { "token": secret }
        }),
    )
    .await
    .unwrap();
    assert!(r.get("error").is_none(), "{r}");
    let out = r["stdout"].as_str().unwrap().to_string();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.first().copied(), Some(secret), "{out}");
    let cmdline = lines.get(1).copied().unwrap_or_default();
    assert!(cmdline.contains("/files/token"), "{out}");
    assert!(!cmdline.contains(secret), "secret in cmdline: {cmdline}");
    assert_eq!(lines.get(2).copied(), Some("600"), "{out}");
    let path = cmdline
        .split(' ')
        .find(|a| a.ends_with("/files/token"))
        .unwrap();
    assert!(
        !Path::new(path).exists(),
        "the file must go with the temp dir"
    );

    let rows = env
        .plugins
        .audit_log(&env.id, None, None, 200)
        .await
        .unwrap();
    assert!(
        rows.iter().all(|row| !row.detail.contains(secret)),
        "secret in the audit table: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.import == "exec#exec-any"
            && row.detail == "program 'sh', 4 arguments, files: token"),
        "{rows:?}"
    );
    // An argument naming a file the request does not carry is an error.
    let r = call(
        &env,
        "exec",
        "exec-any",
        json!({ "command": "cat", "args": ["{{file:missing}}"] }),
    )
    .await
    .unwrap();
    assert!(
        r["error"].as_str().unwrap_or("").contains("file 'missing'"),
        "{r}"
    );
}

/// Connects to 127.0.0.1:<argv[1]>; prints `tcp=ok` or `tcp=denied:<errno>`.
const PY_CONNECT: &str = r#"
import socket, sys
try:
    s = socket.create_connection(("127.0.0.1", int(sys.argv[1])), 3); s.close(); print("tcp=ok")
except OSError as e:
    print("tcp=denied:" + str(e.errno))
"#;

/// The audit entries of `env`'s plugin allowed so far.
async fn allowed(env: &Env) -> Vec<peckboard::db::models::PluginAuditRow> {
    env.plugins
        .audit_log(&env.id, None, Some("allowed"), 200)
        .await
        .unwrap()
}

/// C1 item 1: with `exec.network_programs`, `exec-network` opens the
/// network only for the listed programs the grant keeps; every other
/// granted program runs with the network-denying profile. The audit line
/// says which way each run went.
#[tokio::test]
async fn only_the_listed_network_programs_connect() {
    let _serial = serial();
    if !sandbox_available() || !have_python() || !have("bash") {
        return;
    }
    let edit = |m: &mut Manifest| {
        m.exec.programs = vec!["bash".into(), "python3".into()];
        m.exec.network_programs = vec!["bash".into()];
    };
    let keep_network = |g: &mut Grant| {
        g.capabilities.remove(&Capability::ExecUserEnv);
        g.capabilities.remove(&Capability::ExecHomeRead);
    };
    let env = setup(edit, keep_network).await;
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = tcp.local_addr().unwrap().port().to_string();
    let bash = json!({
        "command": "bash",
        "args": ["-c", format!("if exec 3<>/dev/tcp/127.0.0.1/{port}; then echo tcp=ok; else echo tcp=denied; fi")]
    });
    let python = json!({ "command": "python3", "args": ["-c", PY_CONNECT, port] });

    let r = call(&env, "exec", "exec", bash.clone()).await.unwrap();
    assert_eq!(r["stdout"], "tcp=ok\n", "listed program: {r}");
    let r = call(&env, "exec", "exec", python.clone()).await.unwrap();
    let out = r["stdout"].as_str().unwrap_or("").to_string();
    eprintln!("unlisted program with exec-network granted: {out}");
    if enforced(Part::Tcp) {
        assert!(out.starts_with("tcp=denied"), "unlisted program: {r}");
    }
    let rows = allowed(&env).await;
    let details: Vec<&str> = rows
        .iter()
        .filter(|r| r.import == "exec#exec")
        .map(|r| r.detail.as_str())
        .collect();
    assert!(
        details.contains(&"program 'bash', 2 arguments, network allowed"),
        "{details:?}"
    );
    assert!(
        details.contains(&"program 'python3', 3 arguments, network closed"),
        "{details:?}"
    );

    // The operator narrowed the list away at consent: bash is closed too.
    let env = setup(edit, |g| {
        keep_network(g);
        g.exec_network_programs.clear();
    })
    .await;
    let r = call(&env, "exec", "exec", bash).await.unwrap();
    if enforced(Part::Tcp) {
        assert_eq!(r["stdout"], "tcp=denied\n", "narrowed grant: {r}");
    }
}

/// C1 item 2: `folder_id` (capability `exec-folders`) runs a program in a
/// named Peckboard folder outside the caller's scope and the home
/// directory: it is the working directory and readable, not writable.
/// Without the capability the call is refused and audited; an unknown id is
/// an error.
#[tokio::test]
async fn a_program_runs_in_a_named_folder_only_with_exec_folders() {
    let _serial = serial();
    if !sandbox_available() {
        return;
    }
    let with = |m: &mut Manifest| {
        m.capabilities.insert(Capability::ExecFolders);
    };
    let env = setup(with, no_network).await;
    env.db
        .create_folder(NewFolder {
            id: "c1-repo".into(),
            name: "repo".into(),
            path: env.outside.to_string_lossy().into_owned(),
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .await
        .unwrap();
    // Review L1: a folder is named from a session (its owner may access the
    // folder), never from a call without a caller.
    seed_session(&env, "c1-chat", "c1-user", true).await;
    let from_session = || session_ctx("c1-chat");
    let script = r#"pwd; cat secret; echo; if echo x > here 2>/dev/null; then echo write=yes; else echo write=no; fi"#;
    let run =
        |folder: &str| json!({ "command": "sh", "args": ["-c", script], "folder_id": folder });

    // Without folder_id the folder is out of reach.
    let r = call(
        &env,
        "exec",
        "exec-any",
        json!({ "command": "cat", "args": [env.outside.join("secret")] }),
    )
    .await
    .unwrap();
    assert!(
        !r["stdout"]
            .as_str()
            .unwrap_or("")
            .contains("OUTSIDE-SECRET"),
        "{r}"
    );

    let r = call_in(&env, from_session(), "exec", "exec-any", run("c1-repo"))
        .await
        .unwrap();
    assert_eq!(
        r["stdout"],
        format!("{}\nOUTSIDE-SECRET\nwrite=no\n", env.outside.display()),
        "named folder: {r}"
    );
    assert!(!env.outside.join("here").exists());
    let rows = allowed(&env).await;
    assert!(
        rows.iter().any(|r| r.import == "exec#exec-any"
            && r.detail
                .contains(&format!("in folder {} (id c1-repo)", env.outside.display()))),
        "{rows:?}"
    );

    // An unknown id: an error, nothing runs.
    let r = call_in(
        &env,
        from_session(),
        "exec",
        "exec-any",
        run("no-such-folder"),
    )
    .await;
    let msg = format!("{r:?}");
    assert!(msg.contains("unknown folder id 'no-such-folder'"), "{msg}");

    // Without the capability: denied by the guard and audited.
    let env = setup(with, |g| {
        no_network(g);
        g.capabilities.remove(&Capability::ExecFolders);
    })
    .await;
    env.db
        .create_folder(NewFolder {
            id: "c1-repo".into(),
            name: "repo".into(),
            path: env.outside.to_string_lossy().into_owned(),
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .await
        .unwrap();
    let r = call(&env, "exec", "exec-any", run("c1-repo")).await;
    let msg = format!("{r:?}");
    assert!(
        r.is_err() && msg.contains("denied") && msg.contains("exec-folders"),
        "{msg}"
    );
    assert!(!env.outside.join("here").exists());
    assert!(
        denials(&env)
            .await
            .iter()
            .any(|d| d.detail.contains("exec-folders")),
        "the refusal must be audited"
    );
}

/// Review L1: `folder_id` names only a folder the call's context may
/// access. A call without a caller (here: an MCP context without a session,
/// as a schedule or notification has none) is refused and audited; so is a
/// call from a session that does not exist or whose owner is gone. Refused
/// before any program starts, so this needs no sandbox.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // `serial()` is held for the whole test on purpose
async fn a_named_folder_needs_a_caller_that_may_access_it() {
    let _serial = serial();
    let env = setup(
        |m| {
            m.capabilities.insert(Capability::ExecFolders);
        },
        no_network,
    )
    .await;
    env.db
        .create_folder(NewFolder {
            id: "l1-repo".into(),
            name: "repo".into(),
            path: env.outside.to_string_lossy().into_owned(),
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .await
        .unwrap();
    seed_session(&env, "l1-orphan", "l1-gone", false).await;
    let input = json!({ "command": "sh", "args": ["-c", "echo x > here"], "folder_id": "l1-repo" });
    for (ctx, expected) in [
        (json!({ "folderId": FOLDER_ID }), "without a caller"),
        (json!({}), "without a caller"),
        (session_ctx("l1-no-such-session"), "does not exist"),
        (session_ctx("l1-orphan"), "owner no longer exists"),
    ] {
        let r = call_in(&env, ctx.clone(), "exec", "exec-any", input.clone()).await;
        let msg = format!("{r:?}");
        assert!(
            msg.contains("folder_id 'l1-repo'") && msg.contains(expected),
            "{ctx}: {msg}"
        );
        assert!(!env.outside.join("here").exists(), "{ctx}: a program ran");
    }
    let rows = denials(&env).await;
    for expected in [
        "without a caller",
        "does not exist",
        "owner no longer exists",
    ] {
        assert!(
            rows.iter()
                .any(|d| d.detail.contains("folder_id 'l1-repo'") && d.detail.contains(expected)),
            "refusal '{expected}' must be audited: {rows:?}"
        );
    }
}

/// Branch review 2, not checked without running code: a symlink inside a
/// granted path is resolved before it becomes the working directory. One
/// that leads outside every granted path is refused; one that leads into a
/// read-write granted path runs there, with that path's access.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // `serial()` is held for the whole test on purpose
async fn a_symlink_in_a_granted_path_is_resolved_before_it_becomes_the_working_directory() {
    let _serial = serial();
    if !sandbox_available() {
        return;
    }
    let env = setup(|_| {}, no_network).await;
    let work = env.granted.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::os::unix::fs::symlink(&env.outside, env.readable.join("to-outside")).unwrap();
    std::os::unix::fs::symlink(&work, env.readable.join("to-work")).unwrap();
    let script =
        r#"pwd; if echo x > here 2>/dev/null; then echo write=yes; else echo write=no; fi"#;
    let run = |cwd: &Path| json!({ "command": "sh", "args": ["-c", script], "cwd": cwd.to_string_lossy() });

    let r = call(
        &env,
        "exec",
        "exec-any",
        run(&env.readable.join("to-outside")),
    )
    .await;
    let msg = format!("{r:?}");
    assert!(
        r.is_err() && msg.contains("denied") && msg.contains("working directory"),
        "{msg}"
    );
    assert!(!env.outside.join("here").exists());

    let r = call(&env, "exec", "exec-any", run(&env.readable.join("to-work")))
        .await
        .unwrap();
    assert_eq!(
        r["stdout"],
        format!("{}\nwrite=yes\n", work.display()),
        "symlink into a read-write path: {r}"
    );
    assert!(work.join("here").exists());
}

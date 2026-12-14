//! The **plugin exec profile**: how a program run by a WebAssembly plugin
//! (`exec` / `exec-any`) is confined.
//!
//! Stricter than the agent sandbox (`super`), which starts from "everything
//! readable except the data dir": this profile is an allow-list.
//!
//! - **Environment** cleared to a base set (`PATH`, `HOME`, locale, `TZ`,
//!   `USER` / `LOGNAME`, `TERM=dumb`) plus the name=value pairs the plugin
//!   passes in the call (names on [`env_name_refused`]'s deny-list are
//!   refused: loader, interpreter and tool start-up variables, the base
//!   names, proxies) and, only with capability `exec-user-env`, the user's
//!   custom variables. Nothing else is copied from the server's
//!   environment. `HOME` is the call's temp directory unless the home
//!   directory is readable (`exec-home-read`).
//! - **Temp directory** private to the call (`<data>/plugin-exec/tmp/…`,
//!   created and removed by the caller), set as `TMPDIR` / `TMP` / `TEMP`.
//! - **Writes** only to that directory, the caller's folder and granted
//!   write paths (plus the harmless device nodes [`DEVICE_NODES`]; not the
//!   rest of `/dev`: `/dev/shm`, the user's terminals, sound and video).
//!   A caller's folder or write path that is `/`, the home directory or an
//!   ancestor of it is refused ([`check_writable_roots`]) unless the
//!   operator allowed the plugin to run programs unsandboxed: shell
//!   start-up files and autostart entries would be writable.
//!   `ioctl(2)` on devices opened by the program is refused (Landlock
//!   `IOCTL_DEV`, ABI 5).
//! - **Reads** only from system locations ([`SYSTEM_READ_DIRS`]), the
//!   program's own executable, the caller's folder and granted paths; the
//!   whole home directory only with `exec-home-read` (and even then not
//!   `~/.ssh` or Peckboard's own config unless a path grant names them).
//!   The data dir is never reachable except the call's temp directory.
//! - **Network** without `exec-network`: TCP (Landlock ABI 4), UDP
//!   (ABI 10), path-named Unix sockets outside the writable locations
//!   (ABI 9) and abstract Unix sockets created outside the domain (ABI 6)
//!   are denied. A seccomp filter ([`super::seccomp`], Linux) is added at
//!   every ABI: `socket(2)` fails with `EACCES` for every address family
//!   (`socketpair(2)` still works for `AF_UNIX` stream / seqpacket pairs),
//!   which covers all four parts and what Landlock never covers
//!   ([`Part::OtherSockets`]: SCTP / MPTCP, ICMP "ping" sockets,
//!   `AF_VSOCK`, `AF_BLUETOOTH`, `AF_TIPC`, …). With `exec-network` none of
//!   the socket rules apply.
//! - **Process group**: `setsid(2)` / `setpgid(2)` fail with `EPERM` (the
//!   same seccomp filter, or a small one with `exec-network`), so the group
//!   kill at the end of the call reaches everything the program started.
//! - **Signals** to processes outside the domain refused (ABI 6).
//!
//! What stays open by design is listed by [`known_limits`] (the consent
//! screen shows it): every process's command line under `/proc` is
//! readable, and `exec-home-read` means the whole home directory.
//!
//! Each [`Part`] needs a Landlock ABI or the socket filter; [`enforcement`]
//! says which parts the running system enforces and by which
//! [`Mechanism`] (the grants API shows the others as "not enforced on this
//! system"). Where no sandbox exists at all (not Linux,
//! or Landlock unavailable) [`command`] refuses unless the operator allowed
//! the plugin to run programs unsandboxed. The agent sandbox's mode setting
//! does not apply here: plugin programs are confined whenever the kernel
//! can do it.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::policy::{self, Access, Rule};

/// Env var set on every plugin program naming its confinement
/// (`landlock` or `unsandboxed`).
pub const SANDBOX_ENV: &str = "PECKBOARD_PLUGIN_SANDBOX";

/// The device nodes a program may open (read, write, truncate): only these,
/// not the `/dev` tree, which holds other processes' shared memory
/// (`/dev/shm`), the user's terminals (`/dev/pts/*`, `/dev/tty`) and, on a
/// desktop seat, the microphone and camera.
pub const DEVICE_NODES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
];

/// Read-only system locations of the profile.
pub const SYSTEM_READ_DIRS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/etc",
    "/opt",
    "/nix",
    "/snap",
    "/proc",
    "/sys",
    "/run/systemd/resolve",
];

/// `PATH` when the server has none.
const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Names the base environment copies from the server's when set.
const PASS_THROUGH_ENV: &[&str] = &["LANG", "LC_ALL", "LC_CTYPE", "TZ", "USER", "LOGNAME"];

/// Names only the profile sets; caller-supplied values are ignored
/// (compared without regard to case).
const RESERVED_ENV: &[&str] = &["TMPDIR", "TMP", "TEMP", "PATH", "HOME", SANDBOX_ENV];

/// Whether `name` is one of [`RESERVED_ENV`], in any case.
fn reserved_env(name: &str) -> bool {
    RESERVED_ENV.iter().any(|r| r.eq_ignore_ascii_case(name))
}

/// Environment names a plugin may never pass to its programs (compared
/// without regard to case): the base set, and variables that make a
/// program, its loader or its interpreter run other code or connect
/// elsewhere.
const DENIED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "TMP",
    "TEMP",
    "ENV",
    "IFS",
    // Interpreter start-up code and library paths.
    "PERL5OPT",
    "PERL5LIB",
    "PERLLIB",
    "RUBYOPT",
    "RUBYLIB",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "CLASSPATH",
    "PHPRC",
    "TCLLIBPATH",
    "R_PROFILE_USER",
    // Shell start-up and tracing hooks (`BASH_` does not match these).
    "PS4",
    "BASHOPTS",
    "SHELLOPTS",
    "PROMPT_COMMAND",
    // C library loaders: character-set modules, locales, messages, hosts.
    "GCONV_PATH",
    "LOCPATH",
    "NLSPATH",
    "HOSTALIASES",
    // Programs other programs start.
    "EDITOR",
    "VISUAL",
    "PAGER",
    "MANPAGER",
    "BROWSER",
    "RSYNC_RSH",
    "CVS_RSH",
    // Where connections go and which certificates they trust.
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "FTP_PROXY",
    "RSYNC_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CURL_CA_BUNDLE",
    "REQUESTS_CA_BUNDLE",
];

/// Prefixes of [`DENIED_ENV`] (compared without regard to case). `GIT_`
/// covers `GIT_SSH`, `GIT_SSH_COMMAND`, `GIT_EXEC_PATH`, `GIT_CONFIG*` and
/// `GIT_PROXY_COMMAND`; `LUA_INIT` covers the versioned `LUA_INIT_5_4`.
const DENIED_ENV_PREFIXES: &[&str] = &[
    "LD_",
    "DYLD_",
    "GIT_",
    "SSH_",
    "PYTHON",
    "NODE_",
    "NPM_",
    "BASH_",
    "XDG_",
    "PECKBOARD_",
    "LUA_INIT",
    "LUA_PATH",
    "LUA_CPATH",
    "GEM_",
    "MALLOC_",
    "RESOLV_",
    "TERMINFO",
];

/// Why a plugin may not pass `name` to its programs, or `None` when it may.
pub fn env_name_refused(name: &str) -> Option<String> {
    let upper = name.to_ascii_uppercase();
    if DENIED_ENV.contains(&upper.as_str()) {
        return Some(format!(
            "environment variable '{name}' cannot be set by a plugin (the sandbox sets it, or it changes how programs start or connect)"
        ));
    }
    DENIED_ENV_PREFIXES
        .iter()
        .find(|p| upper.starts_with(*p))
        .map(|p| {
            format!(
                "environment variable '{name}' cannot be set by a plugin (names starting with '{p}' change how programs load or run code)"
            )
        })
}

/// One enforcement part of the profile, each needing a Landlock ABI or the
/// seccomp filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Part {
    /// Reads and writes limited to the profile's locations.
    Files,
    /// Truncating files outside the writable locations.
    FileTruncate,
    /// Signals to processes outside the program's own domain.
    Signals,
    /// Outbound and listening TCP.
    Tcp,
    /// Abstract Unix sockets created outside the domain.
    AbstractUnixSockets,
    /// Path-named Unix sockets outside the writable locations.
    PathUnixSockets,
    /// UDP sends and binds.
    Udp,
    /// Every other socket kind: SCTP / MPTCP, ICMP "ping" sockets, raw and
    /// packet sockets, netlink, `AF_VSOCK`, `AF_BLUETOOTH`, `AF_TIPC`, …,
    /// and datagram `socketpair`s. No Landlock ABI covers them; only the
    /// seccomp filter.
    OtherSockets,
    /// Programs cannot leave the call's process group (`setsid` /
    /// `setpgid`), so they end with the call. Only the seccomp filter.
    ProcessGroup,
}

impl Part {
    /// Every part.
    pub const ALL: [Part; 9] = [
        Part::Files,
        Part::FileTruncate,
        Part::Signals,
        Part::Tcp,
        Part::AbstractUnixSockets,
        Part::PathUnixSockets,
        Part::Udp,
        Part::OtherSockets,
        Part::ProcessGroup,
    ];

    /// The Landlock ABI that enforces this part (kernel documentation,
    /// `Documentation/userspace-api/landlock.rst`); 0 = no Landlock ABI
    /// does (seccomp only).
    pub fn min_abi(self) -> i32 {
        match self {
            Part::Files => 1,
            Part::FileTruncate => 3,
            Part::Tcp => 4,
            Part::Signals | Part::AbstractUnixSockets => 6,
            Part::PathUnixSockets => 9,
            Part::Udp => 10,
            Part::OtherSockets | Part::ProcessGroup => 0,
        }
    }

    /// Whether Landlock at `abi` enforces this part.
    fn landlock_at(self, abi: i32) -> bool {
        self.min_abi() >= 1 && abi >= self.min_abi()
    }

    /// Whether the part is lifted by capability `exec-network`.
    pub fn is_network(self) -> bool {
        matches!(
            self,
            Part::Tcp
                | Part::Udp
                | Part::AbstractUnixSockets
                | Part::PathUnixSockets
                | Part::OtherSockets
        )
    }

    /// Plain words for consent.
    pub fn description(self) -> &'static str {
        match self {
            Part::Files => {
                "programs read and write only system files, the caller's folder, granted paths and their own temp directory"
            }
            Part::FileTruncate => "programs cannot truncate files they may only read",
            Part::Signals => "programs cannot signal processes outside their sandbox",
            Part::Tcp => "programs cannot open TCP connections",
            Part::AbstractUnixSockets => {
                "programs cannot connect to abstract Unix sockets of other processes"
            }
            Part::PathUnixSockets => {
                "programs cannot connect to Unix sockets outside their writable locations"
            }
            Part::Udp => "programs cannot send UDP datagrams",
            Part::OtherSockets => {
                "programs cannot open other kinds of network connection (SCTP, ICMP ping, raw sockets, virtual machine and Bluetooth sockets, local datagram sockets such as the system log)"
            }
            Part::ProcessGroup => {
                "programs cannot detach from the call: everything they start is stopped when the call ends"
            }
        }
    }
}

/// A limit of the profile that stays open by design, in plain words for
/// the consent screen (accepted findings 11 and 12 of the sandbox review).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Limit {
    /// `/proc/<pid>/cmdline` (and status) of every process is readable.
    ProcessList,
    /// `exec-home-read` exposes the whole home directory.
    HomeRead,
}

impl Limit {
    /// Plain words for consent.
    pub fn description(self) -> &'static str {
        match self {
            Limit::ProcessList => {
                "programs can see the list of running processes and the command line of every program you run, including any passwords or tokens written on a command line"
            }
            Limit::HomeRead => {
                "with home-directory reading, programs can read your whole home directory, including saved credentials such as cloud, GitHub, Docker and Kubernetes logins, GPG keys and browser profiles (only ~/.ssh and the Peckboard and Tailscale settings stay hidden)"
            }
        }
    }
}

/// The limits that apply to a plugin's programs: the process list always,
/// the whole home directory with `exec-home-read`.
pub fn known_limits(home_read: bool) -> Vec<Limit> {
    let mut v = vec![Limit::ProcessList];
    if home_read {
        v.push(Limit::HomeRead);
    }
    v
}

/// What enforces a part.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mechanism {
    /// The Landlock domain (the part's [`Part::min_abi`] is available).
    Landlock,
    /// The seccomp filter (network parts and the process group, Linux,
    /// every ABI).
    Seccomp,
}

/// Whether one part is enforced on this system.
#[derive(Clone, Debug, Serialize)]
pub struct PartStatus {
    pub part: Part,
    pub enforced: bool,
    pub min_abi: i32,
    /// What enforces it (empty: not enforced).
    pub mechanisms: Vec<Mechanism>,
    pub description: &'static str,
}

/// What this system enforces for plugin programs.
#[derive(Clone, Debug, Serialize)]
pub struct Enforcement {
    /// An OS sandbox exists for plugin programs. `false`: programs are
    /// refused unless the operator allows a plugin to run them unsandboxed.
    pub sandbox: bool,
    pub platform: &'static str,
    /// Landlock ABI (0 = unavailable).
    pub abi: i32,
    /// The seccomp socket rules are installed for programs without
    /// `exec-network`.
    pub socket_filter: bool,
    /// The seccomp process rules (`setsid` / `setpgid`) are installed for
    /// every program, with or without `exec-network`.
    pub process_filter: bool,
    pub parts: Vec<PartStatus>,
}

impl Enforcement {
    /// The parts this system does not enforce.
    pub fn not_enforced(&self) -> Vec<Part> {
        self.parts
            .iter()
            .filter(|p| !p.enforced)
            .map(|p| p.part)
            .collect()
    }

    /// The parts not enforced for a plugin with (`true`) or without
    /// capability `exec-network`: network parts do not apply when the
    /// network is granted.
    pub fn not_enforced_for(&self, network_granted: bool) -> Vec<Part> {
        self.not_enforced()
            .into_iter()
            .filter(|p| !(network_granted && p.is_network()))
            .collect()
    }
}

/// What the running system enforces for plugin programs, part by part.
/// The grants API reports the parts it does not enforce as "not enforced
/// on this system".
pub fn enforcement() -> Enforcement {
    enforcement_for(super::abi(), seccomp_available())
}

/// The seccomp socket filter can be installed on this system.
pub fn seccomp_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        super::seccomp::available()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Whether a program without `exec-network` also needs the socket filter:
/// always. Even at ABI 10 Landlock's network rules cover only TCP and UDP
/// ports: not SCTP / MPTCP / SMC (kernel Landlock documentation,
/// "Erratum 1: TCP socket identification"), not ICMP datagram ("ping")
/// sockets, which unprivileged users may open where
/// `net.ipv4.ping_group_range` allows (Ubuntu: everyone), and not families
/// that leave the host without IP (`AF_VSOCK`, `AF_BLUETOOTH`, `AF_TIPC`).
/// The parameter stays for callers that report per ABI.
pub fn socket_filter_needed(_abi: i32) -> bool {
    true
}

/// [`enforcement`] for a given Landlock ABI and seccomp availability
/// (tests, documentation). The seccomp filter only counts under a Landlock
/// sandbox (programs refused or run unsandboxed otherwise).
pub fn enforcement_for(abi: i32, seccomp: bool) -> Enforcement {
    let socket_filter = abi >= 1 && seccomp && socket_filter_needed(abi);
    let process_filter = abi >= 1 && seccomp;
    Enforcement {
        sandbox: abi >= 1,
        platform: std::env::consts::OS,
        abi,
        socket_filter,
        process_filter,
        parts: Part::ALL
            .iter()
            .map(|&part| {
                let mut mechanisms = Vec::new();
                if part.landlock_at(abi) {
                    mechanisms.push(Mechanism::Landlock);
                }
                if (socket_filter && part.is_network())
                    || (process_filter && part == Part::ProcessGroup)
                {
                    mechanisms.push(Mechanism::Seccomp);
                }
                PartStatus {
                    part,
                    enforced: !mechanisms.is_empty(),
                    min_abi: part.min_abi(),
                    mechanisms,
                    description: part.description(),
                }
            })
            .collect(),
    }
}

/// How a program was confined.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Confinement {
    Landlock,
    Unsandboxed,
}

impl Confinement {
    pub fn as_str(self) -> &'static str {
        match self {
            Confinement::Landlock => "landlock",
            Confinement::Unsandboxed => "unsandboxed",
        }
    }
}

/// One program run's profile inputs.
#[derive(Clone, Debug, Default)]
pub struct ExecProfile {
    /// The server's data dir: never reachable except [`Self::tmp_dir`].
    pub data_dir: PathBuf,
    /// The call's private temp directory (exists; created by the caller).
    pub tmp_dir: PathBuf,
    /// The caller's folder (writable), if the call has one.
    pub folder: Option<PathBuf>,
    /// Granted read paths.
    pub read_paths: Vec<PathBuf>,
    /// Granted write paths (readable too: Landlock writes need the file
    /// to be opened, and a write-only grant would break most programs).
    pub write_paths: Vec<PathBuf>,
    /// Capability `exec-home-read`.
    pub home_read: bool,
    /// Capability `exec-real-home`: `HOME` is the user's real home
    /// directory. Changes only the environment; the read set stays as
    /// planned (no home directory unless `home_read` or a granted path).
    pub real_home: bool,
    /// Capability `exec-network`.
    pub network: bool,
    /// A working directory inside a granted path (the request's `cwd`),
    /// instead of the caller's folder. Must not be `/`, the home directory
    /// or an ancestor of it.
    pub cwd: Option<PathBuf>,
}

fn canon(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok()
}

/// The profile's Landlock rules for running `executable`.
pub fn plan_rules(profile: &ExecProfile, executable: Option<&Path>) -> Vec<Rule> {
    let path_var = base_path();
    plan_rules_on_path(profile, executable, OsStr::new(&path_var))
}

/// [`plan_rules`] with the server's `PATH` given (tests).
pub fn plan_rules_on_path(
    profile: &ExecProfile,
    executable: Option<&Path>,
    path_var: &OsStr,
) -> Vec<Rule> {
    let home = super::home_dir();
    let mut roots: Vec<(PathBuf, Access)> = SYSTEM_READ_DIRS
        .iter()
        .map(|d| (PathBuf::from(d), Access::ReadOnly))
        .collect();
    if profile.home_read
        && let Some(h) = &home
    {
        roots.push((h.clone(), Access::ReadOnly));
    }
    roots.extend(
        profile
            .read_paths
            .iter()
            .map(|p| (p.clone(), Access::ReadOnly)),
    );
    if let Some(f) = &profile.folder {
        roots.push((f.clone(), Access::ReadWrite));
    }
    roots.extend(
        profile
            .write_paths
            .iter()
            .map(|p| (p.clone(), Access::ReadWrite)),
    );
    roots.push((profile.tmp_dir.clone(), Access::ReadWrite));
    if let Some(exe) = executable {
        roots.push((exe.to_path_buf(), Access::ReadOnly));
    }
    roots.extend(
        DEVICE_NODES
            .iter()
            .map(|d| (PathBuf::from(d), Access::Devices)),
    );

    // Nothing inside the data dir except the call's temp directory, however
    // a root got there (a folder, a granted path).
    let data = canon(&profile.data_dir);
    let tmp = canon(&profile.tmp_dir);
    roots.retain(|(p, _)| match canon(p) {
        Some(c) => {
            !data.as_ref().is_some_and(|d| c.starts_with(d))
                || tmp.as_ref().is_some_and(|t| c.starts_with(t))
        }
        None => false,
    });

    let mut denied = vec![profile.data_dir.clone()];
    if let Some(h) = &home {
        denied.extend(super::HOME_DENIED.iter().map(|d| h.join(d)));
        denied.push(h.join(".ssh"));
    }
    // Never writable: the server binary, and the directories on the
    // server's `PATH` (a program could otherwise plant `git` or `sh` there,
    // which the server, an agent or the user's shell then runs outside the
    // sandbox). Under a writable root they are carved out read-only; a
    // writable root that is one of them becomes read-only. Nothing inside
    // the data dir is re-added (the carve of the data dir covers it).
    let protected = std::env::current_exe()
        .ok()
        .into_iter()
        .chain(std::env::split_paths(path_var).filter(|d| d.is_absolute()))
        .filter_map(|p| canon(&p))
        .filter(|p| !data.as_ref().is_some_and(|d| p.starts_with(d)));
    for p in protected {
        let mut carve = false;
        for (r, a) in roots.iter_mut() {
            if *a != Access::ReadWrite {
                continue;
            }
            match canon(r) {
                Some(c) if c == p => *a = Access::ReadOnly,
                Some(c) if p.starts_with(&c) => carve = true,
                _ => {}
            }
        }
        if carve {
            denied.push(p.clone());
            roots.push((p, Access::ReadOnly));
        }
    }
    policy::plan_allow(&roots, &denied, &policy::read_children)
}

/// The `PATH` programs are resolved on and receive: the server's, or a
/// default when it has none.
fn base_path() -> String {
    std::env::var("PATH")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| DEFAULT_PATH.to_string())
}

/// Find `program` (a bare name) on `path_var`.
pub fn resolve_program(program: &str, path_var: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_var)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(program))
        .find(|c| is_executable(c))
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

/// The base environment for `profile`. `HOME` is the user's real home
/// directory with `exec-home-read` or `exec-real-home`, else the call's
/// temp directory.
pub fn base_env(profile: &ExecProfile) -> Vec<(String, String)> {
    let mut env = vec![("PATH".to_string(), base_path())];
    let tmp = profile.tmp_dir.to_string_lossy().into_owned();
    let home = match (profile.home_read || profile.real_home, super::home_dir()) {
        (true, Some(h)) => h.to_string_lossy().into_owned(),
        _ => tmp.clone(),
    };
    env.push(("HOME".to_string(), home));
    for k in ["TMPDIR", "TMP", "TEMP"] {
        env.push((k.to_string(), tmp.clone()));
    }
    for k in PASS_THROUGH_ENV {
        if let Ok(v) = std::env::var(k) {
            env.push((k.to_string(), v));
        }
    }
    env.push(("TERM".to_string(), "dumb".to_string()));
    env
}

/// How a program is confined at Landlock `abi`: Landlock when there is
/// one, unsandboxed only with the operator's `allow_unsandboxed`, refused
/// otherwise.
pub fn confinement_for(abi: i32, allow_unsandboxed: bool) -> Result<Confinement, String> {
    if abi >= 1 {
        Ok(Confinement::Landlock)
    } else if allow_unsandboxed {
        Ok(Confinement::Unsandboxed)
    } else {
        Err(format!(
            "running programs is refused: this system has no sandbox for plugin programs \
             ({} without Landlock); the operator can allow this plugin to run programs \
             unsandboxed (full access)",
            std::env::consts::OS
        ))
    }
}

/// Refuse a writable root (the caller's folder, a granted write path) or a
/// requested working directory that is `/`, the home directory or an
/// ancestor of it, unless the operator allowed the plugin to run programs
/// unsandboxed: a program could write shell start-up files (`~/.bashrc`,
/// `~/.profile`) and autostart entries (`~/.config/autostart`,
/// `~/.config/systemd/user`) that run outside any sandbox at the next login.
pub fn check_writable_roots(profile: &ExecProfile, allow_unsandboxed: bool) -> Result<(), String> {
    check_writable_roots_with_home(profile, super::home_dir().as_deref(), allow_unsandboxed)
}

/// [`check_writable_roots`] with the home directory given (tests).
pub fn check_writable_roots_with_home(
    profile: &ExecProfile,
    home: Option<&Path>,
    allow_unsandboxed: bool,
) -> Result<(), String> {
    if allow_unsandboxed {
        return Ok(());
    }
    let home = home.and_then(canon);
    let roots = profile
        .folder
        .iter()
        .map(|f| ("the caller's folder", f))
        .chain(
            profile
                .write_paths
                .iter()
                .map(|p| ("the granted write path", p)),
        )
        .chain(profile.cwd.iter().map(|p| ("the working directory", p)));
    for (what, root) in roots {
        // A root that does not exist gets no rule; compare it as given.
        let c = canon(root).unwrap_or_else(|| root.clone());
        let reason = if c == Path::new("/") {
            Some("the root of the filesystem")
        } else if home.as_ref().is_some_and(|h| *h == c) {
            Some("your home directory")
        } else if home.as_ref().is_some_and(|h| h.starts_with(&c)) {
            Some("a folder that contains your home directory")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(format!(
                "running programs is refused: {what} '{}' is {reason}, where a program could \
                 change shell start-up files and autostart entries; use a project folder, \
                 or the operator can allow this plugin to run programs unsandboxed",
                root.display()
            ));
        }
    }
    Ok(())
}

/// The program's environment: the base environment with `extra_env`
/// layered over it. Reserved names ([`RESERVED_ENV`], in any case: the temp
/// names, `PATH`, `HOME`, the sandbox marker) keep the profile's value.
fn layered_env(profile: &ExecProfile, extra_env: &[(String, String)]) -> Vec<(String, String)> {
    let mut env = base_env(profile);
    for (k, v) in extra_env {
        if reserved_env(k) {
            continue;
        }
        env.retain(|(name, _)| name != k);
        env.push((k.clone(), v.clone()));
    }
    env
}

/// Build the command for `program` (a bare name, found on the base `PATH`)
/// under `profile`, with `extra_env` layered over the base environment
/// (reserved names ignored). Refused where no sandbox exists, and for a
/// writable root [`check_writable_roots`] refuses, unless
/// `allow_unsandboxed`. The caller adds arguments, cwd, stdio and the
/// process group.
pub fn command(
    program: &str,
    profile: &ExecProfile,
    extra_env: &[(String, String)],
    allow_unsandboxed: bool,
) -> Result<(tokio::process::Command, Confinement), String> {
    let env = layered_env(profile, extra_env);
    // Resolved on the base `PATH` (the server's), never on a `PATH` the
    // plugin passes: otherwise a plugin granted `exec` for one program
    // could point `PATH` at a directory it writes and run anything under
    // that name.
    let path_var = base_path();
    let exe = resolve_program(program, OsStr::new(&path_var))
        .ok_or_else(|| format!("program '{program}' was not found on PATH"))?;
    check_writable_roots(profile, allow_unsandboxed)?;
    let confinement = confinement_for(super::abi(), allow_unsandboxed)?;

    // The one sanctioned constructor for plugin programs: the profile is
    // applied right here.
    #[allow(clippy::disallowed_methods)]
    let mut cmd = std::process::Command::new(&exe);
    crate::provider::turn::reset_child_signals_std(&mut cmd);
    cmd.env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .env(SANDBOX_ENV, confinement.as_str());

    #[cfg(target_os = "linux")]
    if confinement == Confinement::Landlock {
        use std::os::unix::process::CommandExt;
        let rules = plan_rules(profile, Some(&exe));
        let extra = super::linux::Extra {
            deny_network: !profile.network,
            deny_device_ioctl: true,
        };
        let fd = super::linux::build_ruleset_ext(&rules, extra)
            .map_err(|e| format!("the plugin program sandbox could not be built: {e}"))?;
        let fd = std::sync::Arc::new(fd);
        // The seccomp filter at every Landlock ABI: process rules always,
        // socket rules without `exec-network` (none where seccomp is
        // unavailable; `enforcement` then reports the parts Landlock lacks
        // as not enforced).
        let sockets = !profile.network && socket_filter_needed(super::abi());
        let filter = super::seccomp::ExecFilter::get(!sockets);
        // SAFETY: the closure only makes async-signal-safe syscalls (prctl,
        // landlock_restrict_self, seccomp, close_range / fcntl); the fd
        // stays open because the Arc lives in the closure, which the Command
        // owns until spawn; the filter program is a static.
        unsafe {
            cmd.pre_exec(move || {
                use std::os::fd::AsRawFd;
                // Sets `no_new_privs`, which the seccomp filter needs.
                super::linux::restrict_self(fd.as_raw_fd())?;
                if let Some(filter) = filter {
                    filter.install()?;
                }
                cloexec_from_3()
            });
        }
    }
    Ok((tokio::process::Command::from(cmd), confinement))
}

/// Mark every descriptor from 3 up close-on-exec, in the forked child. A
/// descriptor the server inherited or opened without `O_CLOEXEC` (a file
/// outside the sandbox, a socket) would otherwise pass to the program, and
/// Landlock and the socket filter only check new opens and new sockets.
/// `close_range(CLOSE_RANGE_CLOEXEC)` (Linux 5.11); on older kernels
/// `fcntl` over the descriptor table. Stdio (0–2) is already in place;
/// `std`'s exec-error pipe is close-on-exec already. Async-signal-safe.
#[cfg(target_os = "linux")]
fn cloexec_from_3() -> std::io::Result<()> {
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
    // SAFETY: plain syscall between fork and exec.
    let rc = unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, CLOSE_RANGE_CLOEXEC) };
    if rc == 0 {
        return Ok(());
    }
    // SAFETY: zeroed rlimit is a valid out-param; plain syscalls.
    let max = unsafe {
        let mut lim: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 {
            lim.rlim_cur.min(1 << 20) as i32
        } else {
            1024
        }
    };
    for fd in 3..max {
        // SAFETY: fcntl on a possibly closed fd only fails with EBADF.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 || flags & libc::FD_CLOEXEC != 0 {
            continue;
        }
        // SAFETY: as above, on an open fd.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_follow_the_kernel_abi() {
        let e = enforcement_for(8, false);
        assert!(e.sandbox);
        assert!(!e.socket_filter);
        assert!(!e.process_filter);
        assert_eq!(
            e.not_enforced(),
            vec![
                Part::PathUnixSockets,
                Part::Udp,
                Part::OtherSockets,
                Part::ProcessGroup
            ],
            "ABI 8 lacks path-named Unix socket (9) and UDP (10) rules; no ABI covers the rest"
        );
        assert_eq!(e.not_enforced_for(true), vec![Part::ProcessGroup]);
        let none = enforcement_for(0, false);
        assert!(!none.sandbox);
        assert_eq!(none.not_enforced().len(), Part::ALL.len());
        assert_eq!(
            enforcement_for(10, false).not_enforced(),
            vec![Part::OtherSockets, Part::ProcessGroup]
        );
        assert_eq!(enforcement_for(4, false).not_enforced_for(false).len(), 6);
    }

    fn mechanisms(e: &Enforcement, part: Part) -> Vec<Mechanism> {
        e.parts
            .iter()
            .find(|p| p.part == part)
            .unwrap()
            .mechanisms
            .clone()
    }

    #[test]
    fn the_socket_filter_covers_the_network_parts_landlock_lacks() {
        use Mechanism::{Landlock, Seccomp};
        let e = enforcement_for(8, true);
        assert!(e.socket_filter);
        assert!(e.not_enforced().is_empty(), "{:?}", e.not_enforced());
        assert_eq!(mechanisms(&e, Part::Udp), vec![Seccomp]);
        assert_eq!(mechanisms(&e, Part::PathUnixSockets), vec![Seccomp]);
        assert_eq!(mechanisms(&e, Part::Tcp), vec![Landlock, Seccomp]);
        assert_eq!(mechanisms(&e, Part::Files), vec![Landlock]);
        // Old kernels: the filter covers every network part, not files.
        let old = enforcement_for(1, true);
        assert_eq!(
            old.not_enforced(),
            vec![Part::FileTruncate, Part::Signals],
            "{:?}",
            old.parts
        );
        // ABI 10 has UDP but still not SCTP, ICMP or other families: the
        // filter stays (sandbox review).
        let new = enforcement_for(10, true);
        assert!(new.socket_filter);
        assert_eq!(mechanisms(&new, Part::Udp), vec![Landlock, Seccomp]);
        assert!(new.not_enforced().is_empty());
        // No Landlock: no sandbox, the filter does not count.
        let none = enforcement_for(0, true);
        assert!(!none.socket_filter);
        assert!(!none.process_filter);
        assert_eq!(none.not_enforced().len(), Part::ALL.len());
        assert!(socket_filter_needed(9) && socket_filter_needed(10));
        // The process group is the filter's too, with or without network.
        assert_eq!(mechanisms(&e, Part::ProcessGroup), vec![Seccomp]);
        assert!(e.process_filter);
        assert!(e.not_enforced_for(true).is_empty());
    }

    /// Finding 14: a new Landlock without seccomp (other architectures)
    /// does not report the network as closed: other socket families and
    /// the process group stay "not enforced".
    #[test]
    fn without_seccomp_other_sockets_and_the_process_group_are_reported_open() {
        let e = enforcement_for(10, false);
        let open = e.not_enforced_for(false);
        assert!(open.contains(&Part::OtherSockets), "{open:?}");
        assert!(open.contains(&Part::ProcessGroup), "{open:?}");
        assert!(Part::OtherSockets.is_network());
        assert!(!Part::ProcessGroup.is_network());
        assert_eq!(Part::OtherSockets.min_abi(), 0);
        assert!(
            e.parts
                .iter()
                .find(|p| p.part == Part::OtherSockets)
                .is_some_and(|p| p.mechanisms.is_empty())
        );
        // With exec-network the other families are granted, not a gap.
        assert_eq!(e.not_enforced_for(true), vec![Part::ProcessGroup]);
    }

    /// Findings 11 and 12: the accepted limits are spelled out for consent.
    #[test]
    fn accepted_limits_are_described_in_plain_words() {
        assert_eq!(known_limits(false), vec![Limit::ProcessList]);
        assert_eq!(
            known_limits(true),
            vec![Limit::ProcessList, Limit::HomeRead]
        );
        assert!(Limit::ProcessList.description().contains("command line"));
        let home = Limit::HomeRead.description();
        assert!(home.contains("whole home directory"), "{home}");
        assert!(home.contains("credentials"), "{home}");
    }

    /// Finding 7: names a plugin may not pass, case-insensitively.
    #[test]
    fn plugin_environment_names_on_the_deny_list_are_refused() {
        for name in [
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            "TMPDIR",
            "TMP",
            "TEMP",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "DYLD_INSERT_LIBRARIES",
            "GIT_SSH_COMMAND",
            "GIT_CONFIG_COUNT",
            "SSH_AUTH_SOCK",
            "PYTHONPATH",
            "PYTHONSTARTUP",
            "NODE_OPTIONS",
            "NPM_CONFIG_PREFIX",
            "BASH_ENV",
            "XDG_CONFIG_HOME",
            "PECKBOARD_PLUGIN_SANDBOX",
            "ENV",
            "IFS",
            "PERL5OPT",
            "RUBYOPT",
            "JAVA_TOOL_OPTIONS",
            "http_proxy",
            "HTTP_PROXY",
            "https_proxy",
            "HTTPS_PROXY",
            "all_proxy",
            "ALL_PROXY",
            "no_proxy",
            "NO_PROXY",
            "ld_preload",
            "Path",
        ] {
            assert!(env_name_refused(name).is_some(), "{name} must be refused");
        }
        for name in [
            "PECK_DECLARED",
            "GITHUB_REPO",
            "API_BASE",
            "LANG_HINT",
            "MY_PATH",
        ] {
            assert_eq!(env_name_refused(name), None, "{name} is allowed");
        }
    }

    /// Finding 8: `/`, the home directory and its ancestors are refused as
    /// the caller's folder or a write path, unless allowed unsandboxed;
    /// folders below the home directory are fine.
    #[test]
    fn a_writable_root_at_or_above_home_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home/user");
        let project = home.join("src/project");
        std::fs::create_dir_all(&project).unwrap();
        let with = |folder: Option<&Path>, write: &[&Path]| ExecProfile {
            folder: folder.map(Path::to_path_buf),
            write_paths: write.iter().map(|p| p.to_path_buf()).collect(),
            ..Default::default()
        };
        let check = |p: &ExecProfile, allow: bool| {
            check_writable_roots_with_home(p, Some(home.as_path()), allow)
        };
        let home_parent = root.join("home");
        for bad in [
            Path::new("/"),
            home.as_path(),
            home_parent.as_path(),
            root.as_path(),
        ] {
            let err = check(&with(Some(bad), &[]), false).unwrap_err();
            assert!(err.contains("refused"), "{err}");
            assert!(err.contains(&bad.display().to_string()), "{err}");
            let err = check(&with(Some(project.as_path()), &[bad]), false).unwrap_err();
            assert!(err.contains("write path"), "{err}");
            assert!(check(&with(Some(bad), &[bad]), true).is_ok());
        }
        // A symlink to the home directory is the home directory.
        #[cfg(unix)]
        {
            let link = root.join("link-home");
            std::os::unix::fs::symlink(&home, &link).unwrap();
            assert!(check(&with(Some(link.as_path()), &[]), false).is_err());
        }
        let src = home.join("src");
        assert!(check(&with(Some(project.as_path()), &[src.as_path()]), false).is_ok());
        assert!(check(&with(None, &[]), false).is_ok());
        // `/` is refused even when the home directory is unknown.
        assert!(
            check_writable_roots_with_home(&with(Some(Path::new("/")), &[]), None, false).is_err()
        );
    }

    /// Step 4 of A6b: on a Linux box with Landlock and seccomp (the build
    /// box: ABI 8), nothing of the network and the process group is left
    /// unenforced for a plugin without `exec-network`.
    #[test]
    fn this_system_enforces_every_network_part_without_exec_network() {
        let e = enforcement();
        if !(e.sandbox && seccomp_available()) {
            eprintln!("skipping: no Landlock or no seccomp on this system");
            return;
        }
        let open: Vec<Part> = e
            .not_enforced_for(false)
            .into_iter()
            .filter(|p| p.is_network() || *p == Part::ProcessGroup)
            .collect();
        assert!(open.is_empty(), "unenforced parts: {open:?}");
        assert_eq!(e.socket_filter, socket_filter_needed(e.abi));
        assert!(e.process_filter);
    }

    /// `Seccomp_filters:` of a `/proc/<pid>/status` text.
    #[cfg(target_os = "linux")]
    fn seccomp_filters(status: &str) -> u32 {
        status
            .lines()
            .find_map(|l| l.strip_prefix("Seccomp_filters:"))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    }

    /// One filter is installed for every program: with the socket rules
    /// without `exec-network`, the process rules alone with it.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn one_seccomp_filter_is_installed_with_and_without_exec_network() {
        let e = enforcement();
        if !e.sandbox {
            eprintln!("skipping: Landlock unavailable");
            return;
        }
        let own = seccomp_filters(&std::fs::read_to_string("/proc/self/status").unwrap());
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let call = root.join("call");
        std::fs::create_dir_all(&call).unwrap();
        for network in [false, true] {
            let profile = ExecProfile {
                data_dir: root.join("data"),
                tmp_dir: call.clone(),
                network,
                ..Default::default()
            };
            let (mut cmd, confinement) = command("cat", &profile, &[], false).unwrap();
            assert_eq!(confinement, Confinement::Landlock);
            let out = cmd.arg("/proc/self/status").output().await.unwrap();
            assert!(out.status.success(), "{out:?}");
            let child = seccomp_filters(&String::from_utf8_lossy(&out.stdout));
            let expected = own + u32::from(e.process_filter);
            assert_eq!(child, expected, "network={network}");
        }
    }

    #[test]
    fn rules_never_reach_into_the_data_dir_except_the_call_temp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let data = root.join("data");
        let call_tmp = data.join("plugin-exec/tmp/p-1-1");
        let folder = root.join("project");
        let sneaky = data.join("plugins");
        for d in [&call_tmp, &folder, &sneaky] {
            std::fs::create_dir_all(d).unwrap();
        }
        let profile = ExecProfile {
            data_dir: data.clone(),
            tmp_dir: call_tmp.clone(),
            folder: Some(folder.clone()),
            read_paths: vec![sneaky.clone(), root.clone()],
            write_paths: vec![],
            home_read: false,
            real_home: false,
            network: false,
            cwd: None,
        };
        let rules = plan_rules(&profile, None);
        let has = |p: &Path, a: Access| rules.iter().any(|r| r.path == p && r.access == a);
        assert!(has(&call_tmp, Access::ReadWrite));
        assert!(has(&folder, Access::ReadWrite));
        assert!(rules.iter().all(|r| r.path != data && r.path != sneaky));
        // The granted `root` contains the data dir: carved, not granted.
        assert!(has(&root, Access::ListOnly));
        assert!(rules.iter().all(|r| r.path != Path::new("/")));
    }

    #[test]
    fn base_env_points_temp_and_home_at_the_call_directory() {
        let profile = ExecProfile {
            tmp_dir: PathBuf::from("/x/tmp"),
            ..Default::default()
        };
        let env = base_env(&profile);
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("TMPDIR"), Some("/x/tmp"));
        assert_eq!(get("TMP"), Some("/x/tmp"));
        assert_eq!(get("TEMP"), Some("/x/tmp"));
        assert_eq!(get("HOME"), Some("/x/tmp"));
        assert!(get("PATH").is_some());
    }

    /// Review L3: `PATH`, `HOME` and the temp names keep the profile's
    /// values whatever the case of a user-environment name.
    #[test]
    fn reserved_names_keep_the_profile_value_in_any_case() {
        let profile = ExecProfile {
            tmp_dir: PathBuf::from("/x/tmp"),
            ..Default::default()
        };
        let base = base_env(&profile);
        let extra: Vec<(String, String)> = [
            ("PATH", "/evil/bin"),
            ("HOME", "/evil/home"),
            ("Path", "/evil/bin"),
            ("home", "/evil/home"),
            ("tmpdir", "/evil/tmp"),
            ("Peckboard_Plugin_Sandbox", "none"),
            ("PECK_OK", "yes"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let env = layered_env(&profile, &extra);
        assert!(
            env.iter()
                .all(|(_, v)| !v.starts_with("/evil") && v != "none"),
            "{env:?}"
        );
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("HOME").as_deref(), Some("/x/tmp"));
        assert_eq!(
            get("PATH"),
            base.iter()
                .find(|(n, _)| n == "PATH")
                .map(|(_, v)| v.clone())
        );
        assert_eq!(get("PECK_OK").as_deref(), Some("yes"));
    }

    /// Review L3: names that load or run code, start other programs or
    /// redirect connections, one class at a time.
    #[test]
    fn code_loading_and_redirecting_names_are_refused() {
        let classes: &[(&str, &[&str])] = &[
            (
                "interpreters",
                &[
                    "PERL5LIB",
                    "PERLLIB",
                    "PERL5OPT",
                    "RUBYLIB",
                    "RUBYOPT",
                    "GEM_HOME",
                    "GEM_PATH",
                    "LUA_INIT",
                    "LUA_INIT_5_4",
                    "LUA_PATH",
                    "LUA_PATH_5_4",
                    "LUA_CPATH",
                    "PHPRC",
                    "TCLLIBPATH",
                    "R_PROFILE_USER",
                ],
            ),
            (
                "java",
                &[
                    "_JAVA_OPTIONS",
                    "JDK_JAVA_OPTIONS",
                    "JAVA_TOOL_OPTIONS",
                    "CLASSPATH",
                ],
            ),
            (
                "shell",
                &["PS4", "BASHOPTS", "SHELLOPTS", "PROMPT_COMMAND", "ENV"],
            ),
            (
                "libc",
                &[
                    "GCONV_PATH",
                    "LOCPATH",
                    "NLSPATH",
                    "HOSTALIASES",
                    "MALLOC_CHECK_",
                    "MALLOC_ARENA_MAX",
                    "RESOLV_HOST_CONF",
                    "TERMINFO",
                    "TERMINFO_DIRS",
                ],
            ),
            (
                "programs started by programs",
                &[
                    "EDITOR",
                    "VISUAL",
                    "PAGER",
                    "MANPAGER",
                    "BROWSER",
                    "RSYNC_RSH",
                    "CVS_RSH",
                    "GIT_SSH",
                    "GIT_SSH_COMMAND",
                    "GIT_EXEC_PATH",
                    "GIT_CONFIG_GLOBAL",
                    "GIT_PROXY_COMMAND",
                ],
            ),
            (
                "connections",
                &[
                    "FTP_PROXY",
                    "ftp_proxy",
                    "RSYNC_PROXY",
                    "SSL_CERT_FILE",
                    "SSL_CERT_DIR",
                    "CURL_CA_BUNDLE",
                    "REQUESTS_CA_BUNDLE",
                ],
            ),
        ];
        for (class, names) in classes {
            for name in *names {
                assert!(
                    env_name_refused(name).is_some(),
                    "{class}: {name} must be refused"
                );
                let lower = name.to_ascii_lowercase();
                assert!(
                    env_name_refused(&lower).is_some(),
                    "{class}: {lower} must be refused"
                );
            }
        }
        // Names that only share a beginning with a refused one stay allowed.
        for name in ["LUA_SCRIPT_DIR", "PAGER_TITLE", "TERM", "GEMINI_KEY"] {
            assert_eq!(env_name_refused(name), None, "{name} is allowed");
        }
    }

    #[test]
    fn real_home_sets_home_without_widening_the_read_set() {
        let Some(home) = super::super::home_dir() else {
            eprintln!("skipped: no home directory");
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let profile = ExecProfile {
            data_dir: tmp.path().join("data"),
            tmp_dir: tmp.path().join("call"),
            real_home: true,
            ..Default::default()
        };
        std::fs::create_dir_all(&profile.tmp_dir).unwrap();
        let env = base_env(&profile);
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("HOME"), Some(home.to_string_lossy().into_owned()));
        // Same rules as without it: no rule reaches the home directory.
        let with = plan_rules(&profile, None);
        let without = plan_rules(
            &ExecProfile {
                real_home: false,
                ..profile.clone()
            },
            None,
        );
        assert_eq!(
            with.iter().map(|r| (&r.path, r.access)).collect::<Vec<_>>(),
            without
                .iter()
                .map(|r| (&r.path, r.access))
                .collect::<Vec<_>>()
        );
        assert!(with.iter().all(|r| r.path != home));
    }

    #[test]
    fn a_working_directory_at_or_above_home_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home/user");
        let repo = home.join("src/repo");
        std::fs::create_dir_all(&repo).unwrap();
        let with = |cwd: &Path| ExecProfile {
            cwd: Some(cwd.to_path_buf()),
            ..Default::default()
        };
        for bad in [Path::new("/"), home.as_path(), root.join("home").as_path()] {
            let err = check_writable_roots_with_home(&with(bad), Some(home.as_path()), false)
                .unwrap_err();
            assert!(err.contains("working directory"), "{err}");
        }
        assert!(check_writable_roots_with_home(&with(&repo), Some(home.as_path()), false).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_plugin_path_does_not_choose_the_program() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("peck-a6-planted-program");
        std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let profile = ExecProfile {
            data_dir: tmp.path().join("data"),
            tmp_dir: tmp.path().join("call"),
            ..Default::default()
        };
        let extra = vec![("PATH".to_string(), bin.to_string_lossy().into_owned())];
        let err = command("peck-a6-planted-program", &profile, &extra, true)
            .err()
            .expect("a program only on the plugin's PATH is not found");
        assert!(err.contains("not found"), "{err}");
    }

    /// Sandbox review: a directory on the server's `PATH` is never writable
    /// for a program, even inside the caller's folder (a planted `git` would
    /// run unsandboxed in the server or an agent), and a folder that is
    /// itself on `PATH` is read-only.
    #[test]
    fn directories_on_the_server_path_are_never_writable() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let folder = root.join("project");
        let bin = folder.join("bin");
        let src = folder.join("src");
        let call = root.join("call");
        for d in [&bin, &src, &call] {
            std::fs::create_dir_all(d).unwrap();
        }
        let profile = ExecProfile {
            data_dir: root.join("data"),
            tmp_dir: call.clone(),
            folder: Some(folder.clone()),
            ..Default::default()
        };
        let path_var = std::env::join_paths([Path::new("/usr/bin"), &bin]).unwrap();
        let rules = plan_rules_on_path(&profile, None, &path_var);
        let of = |p: &Path| {
            rules
                .iter()
                .filter(|r| r.path == p)
                .map(|r| r.access)
                .collect::<Vec<_>>()
        };
        assert_eq!(of(&bin), vec![Access::ReadOnly], "{rules:?}");
        assert_eq!(of(&src), vec![Access::ReadWrite], "{rules:?}");
        assert_eq!(of(&folder), vec![Access::ListOnly], "{rules:?}");
        assert_eq!(of(&call), vec![Access::ReadWrite]);

        // The folder itself on PATH: read-only.
        let path_var = std::env::join_paths([&folder]).unwrap();
        let rules = plan_rules_on_path(&profile, None, &path_var);
        assert!(
            rules
                .iter()
                .all(|r| !(r.path.starts_with(&folder) && r.access == Access::ReadWrite)),
            "{rules:?}"
        );
        assert!(
            rules
                .iter()
                .any(|r| r.path == folder && r.access == Access::ReadOnly)
        );
    }

    /// Sandbox review: without Landlock a program is refused unless the
    /// grant carries the operator's "allow unsandboxed" bit.
    #[test]
    fn without_a_sandbox_programs_are_refused_unless_allowed_unsandboxed() {
        let err = confinement_for(0, false).unwrap_err();
        assert!(err.contains("refused"), "{err}");
        assert_eq!(confinement_for(0, true), Ok(Confinement::Unsandboxed));
        assert_eq!(confinement_for(1, false), Ok(Confinement::Landlock));
        assert_eq!(confinement_for(8, true), Ok(Confinement::Landlock));
    }
}

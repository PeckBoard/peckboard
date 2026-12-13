//! Landlock backend: raw syscalls (no extra dependency — `libc` already
//! carries the syscall numbers). The ruleset is built in the parent (opening
//! path fds allocates, so it must happen before fork); the `pre_exec` hook
//! only calls `prctl(PR_SET_NO_NEW_PRIVS)` and `landlock_restrict_self`,
//! both async-signal-safe. Children inherit the domain, so everything the
//! agent process runs is confined too.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::sync::OnceLock;

use super::policy::{Access, Rule};

const CREATE_RULESET_VERSION: u32 = 1 << 0;
const RULE_PATH_BENEATH: libc::c_int = 1;

const FS_EXECUTE: u64 = 1 << 0;
const FS_WRITE_FILE: u64 = 1 << 1;
const FS_READ_FILE: u64 = 1 << 2;
const FS_READ_DIR: u64 = 1 << 3;
const FS_REMOVE_DIR: u64 = 1 << 4;
const FS_REMOVE_FILE: u64 = 1 << 5;
const FS_MAKE_CHAR: u64 = 1 << 6;
const FS_MAKE_DIR: u64 = 1 << 7;
const FS_MAKE_REG: u64 = 1 << 8;
const FS_MAKE_SOCK: u64 = 1 << 9;
const FS_MAKE_FIFO: u64 = 1 << 10;
const FS_MAKE_BLOCK: u64 = 1 << 11;
const FS_MAKE_SYM: u64 = 1 << 12;
const FS_REFER: u64 = 1 << 13; // ABI 2
const FS_TRUNCATE: u64 = 1 << 14; // ABI 3
/// `ioctl(2)` on character and block devices opened after the restriction.
/// ABI 5.
const FS_IOCTL_DEV: u64 = 1 << 15;
/// Look up (connect / send to) a path-named Unix socket. ABI 9.
const FS_RESOLVE_UNIX: u64 = 1 << 16;

/// Rights that can be granted on a non-directory. Anything else on a file
/// rule is `EINVAL`.
const FILE_RIGHTS: u64 = FS_EXECUTE | FS_WRITE_FILE | FS_READ_FILE | FS_TRUNCATE;

// Network rights (`handled_access_net`). TCP: ABI 4; UDP: ABI 10.
const NET_BIND_TCP: u64 = 1 << 0;
const NET_CONNECT_TCP: u64 = 1 << 1;
const NET_BIND_UDP: u64 = 1 << 2;
const NET_CONNECT_SEND_UDP: u64 = 1 << 3;

// Scopes. Both ABI 6.
const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
const SCOPE_SIGNAL: u64 = 1 << 1;

/// Restrictions beyond the filesystem rules. The default is what the agent
/// sandbox has always applied: filesystem rules plus signal scoping.
#[derive(Clone, Copy, Debug, Default)]
pub struct Extra {
    /// Deny outbound network: TCP bind / connect (ABI 4), UDP bind / send
    /// (ABI 10), abstract Unix sockets created outside the domain (ABI 6)
    /// and path-named Unix sockets outside the writable rules (ABI 9).
    /// Parts the running kernel does not know are left out silently; the
    /// caller reports them (see `super::plugin_exec::Part`).
    pub deny_network: bool,
    /// Handle `LANDLOCK_ACCESS_FS_IOCTL_DEV` (ABI 5) and grant it on no
    /// rule: device `ioctl`s on devices opened inside the domain fail
    /// (descriptors opened before, such as stdio, are not affected).
    pub deny_device_ioctl: bool,
}

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

/// The kernel's Landlock ABI version, probed once. 0 = unavailable (kernel
/// too old, or the LSM not enabled).
pub fn abi() -> i32 {
    static ABI: OnceLock<i32> = OnceLock::new();
    *ABI.get_or_init(|| {
        // SAFETY: the documented version probe — NULL attr, size 0.
        let v = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0usize,
                CREATE_RULESET_VERSION,
            )
        };
        if v < 0 { 0 } else { v as i32 }
    })
}

fn handled_fs(abi: i32) -> u64 {
    let mut h = FS_EXECUTE
        | FS_WRITE_FILE
        | FS_READ_FILE
        | FS_READ_DIR
        | FS_REMOVE_DIR
        | FS_REMOVE_FILE
        | FS_MAKE_CHAR
        | FS_MAKE_DIR
        | FS_MAKE_REG
        | FS_MAKE_SOCK
        | FS_MAKE_FIFO
        | FS_MAKE_BLOCK
        | FS_MAKE_SYM;
    if abi >= 2 {
        h |= FS_REFER;
    }
    if abi >= 3 {
        h |= FS_TRUNCATE;
    }
    h
}

fn rights(access: Access, handled: u64) -> u64 {
    let r = match access {
        Access::ReadOnly => FS_EXECUTE | FS_READ_FILE | FS_READ_DIR,
        Access::ReadWrite => handled & !FS_IOCTL_DEV,
        Access::ListOnly => FS_READ_DIR,
        Access::Devices => FS_READ_FILE | FS_WRITE_FILE | FS_READ_DIR | FS_TRUNCATE,
    };
    r & handled
}

/// Build a Landlock ruleset fd from planned rules. Paths that vanished or
/// cannot be opened are skipped (they simply stay inaccessible).
pub fn build_ruleset(rules: &[Rule]) -> io::Result<OwnedFd> {
    build_ruleset_ext(rules, Extra::default())
}

/// [`build_ruleset`] with the extra restrictions of `extra`, each applied
/// only where the kernel's ABI has it.
pub fn build_ruleset_ext(rules: &[Rule], extra: Extra) -> io::Result<OwnedFd> {
    let abi = abi();
    if abi < 1 {
        return Err(io::Error::other("Landlock is not available on this kernel"));
    }
    let mut handled = handled_fs(abi);
    let mut net = 0;
    let mut scoped = if abi >= 6 { SCOPE_SIGNAL } else { 0 };
    if extra.deny_network {
        if abi >= 4 {
            net |= NET_BIND_TCP | NET_CONNECT_TCP;
        }
        if abi >= 10 {
            net |= NET_BIND_UDP | NET_CONNECT_SEND_UDP;
        }
        if abi >= 6 {
            scoped |= SCOPE_ABSTRACT_UNIX_SOCKET;
        }
        // Granted with `Access::ReadWrite` (which is "everything handled"),
        // so sockets stay reachable inside the writable rules only.
        if abi >= 9 {
            handled |= FS_RESOLVE_UNIX;
        }
    }
    if extra.deny_device_ioctl && abi >= 5 {
        handled |= FS_IOCTL_DEV;
    }
    let attr = RulesetAttr {
        handled_access_fs: handled,
        handled_access_net: net,
        scoped,
    };
    // SAFETY: attr is a valid, fully initialised struct of the given size;
    // older kernels accept the larger size because the trailing fields they
    // don't know are zero.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const RulesetAttr,
            std::mem::size_of::<RulesetAttr>(),
            0u32,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the syscall returned a fresh fd we now own.
    let ruleset = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    for rule in rules {
        let Ok(cpath) = CString::new(rule.path.as_os_str().as_bytes()) else {
            continue;
        };
        // SAFETY: valid NUL-terminated path; O_PATH opens without access.
        let pfd = unsafe { libc::open(cpath.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if pfd < 0 {
            continue;
        }
        // SAFETY: fresh fd from open(2).
        let pfd = unsafe { OwnedFd::from_raw_fd(pfd) };
        // SAFETY: zeroed stat is a valid out-param.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid fd and out-pointer.
        if unsafe { libc::fstat(pfd.as_raw_fd(), &mut st) } != 0 {
            continue;
        }
        let is_dir = st.st_mode & libc::S_IFMT == libc::S_IFDIR;
        let mut allowed = rights(rule.access, handled);
        if !is_dir {
            allowed &= FILE_RIGHTS;
        }
        if allowed == 0 {
            continue;
        }
        let pb = PathBeneathAttr {
            allowed_access: allowed,
            parent_fd: pfd.as_raw_fd(),
        };
        // SAFETY: valid ruleset fd, rule type and attr pointer.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset.as_raw_fd(),
                RULE_PATH_BENEATH,
                &pb as *const PathBeneathAttr,
                0u32,
            )
        };
        if rc != 0 {
            tracing::debug!(
                path = %rule.path.display(),
                "landlock_add_rule failed: {}",
                io::Error::last_os_error()
            );
        }
    }
    Ok(ruleset)
}

/// Runs in the forked child, before exec: no allocation, only syscalls.
pub fn restrict_self(ruleset_fd: i32) -> io::Result<()> {
    // SAFETY: plain prctl/syscall in the child between fork and exec.
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::syscall(libc::SYS_landlock_restrict_self, ruleset_fd, 0u32) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Finding 13 of the sandbox review: `IOCTL_DEV`, once handled, is
    /// granted on no rule (not even the read-write ones), and the agent
    /// sandbox's rights are unchanged when it is not handled.
    #[test]
    fn device_ioctl_is_handled_but_granted_on_no_rule() {
        let plain = handled_fs(8);
        assert_eq!(plain & FS_IOCTL_DEV, 0);
        let handled = plain | FS_IOCTL_DEV;
        for a in [
            Access::ReadOnly,
            Access::ReadWrite,
            Access::ListOnly,
            Access::Devices,
        ] {
            assert_eq!(rights(a, handled) & FS_IOCTL_DEV, 0);
        }
        assert_eq!(rights(Access::ReadWrite, plain), plain);
        assert_eq!(rights(Access::ReadWrite, handled), plain);
    }
}

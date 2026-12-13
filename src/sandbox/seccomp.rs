//! Seccomp-BPF **socket filter** of the plugin exec profile (Linux).
//!
//! Landlock confines UDP only from ABI 10 and path-named Unix sockets only
//! from ABI 9; most installed kernels are older. For a program run by a
//! plugin without `exec-network` this filter closes both gaps whatever the
//! Landlock ABI: `socket(2)` fails with `EACCES` for **every** address
//! family (so TCP, UDP, raw, `AF_UNIX` path-named and abstract, netlink,
//! packet, and also families that reach outside the host without IP such
//! as `AF_VSOCK`, `AF_BLUETOOTH`, `AF_TIPC`). `socketpair(2)` is left
//! alone: programs use it for their own pipes, and its ends can reach no
//! stream socket outside the pair (a datagram end can still address a
//! path-named datagram socket such as `/dev/log`; see
//! `design/plugin-runtime/experiments/seccomp-sockets.md`).
//!
//! Also closed, because they would bypass the `socket(2)` check:
//! - `socketcall(2)` with call `SYS_SOCKET` on architectures that have the
//!   multiplexer (the i386 / 32-bit ARM compat ABIs here); its other calls
//!   (`socketpair`, `send`, …) pass.
//! - `io_uring_setup` / `_enter` / `_register` fail with `EPERM` (as when
//!   the `kernel.io_uring_disabled` sysctl is set): `IORING_OP_SOCKET`
//!   creates sockets without the `socket` syscall.
//!
//! The filter checks the architecture: a known compat ABI (32-bit code on
//! a 64-bit kernel, `int 0x80`) gets its own syscall numbers, x32 numbers
//! are folded onto x86-64's, and any other architecture value kills the
//! process. Hand-written classic BPF (no dependency); supported targets are
//! x86-64 and AArch64, elsewhere [`available`] is `false` and the profile
//! reports the parts as Landlock alone covers them.
//!
//! The program is built in the parent; [`install`] runs in the forked child
//! after `no_new_privs` (set by the Landlock step) and only makes one
//! syscall.

use std::io;
use std::sync::OnceLock;

// Classic BPF opcodes (`linux/filter.h`, `linux/bpf_common.h`).
const BPF_LD: u16 = 0x00;
const BPF_W: u16 = 0x00;
const BPF_ABS: u16 = 0x20;
const BPF_ALU: u16 = 0x04;
const BPF_AND: u16 = 0x50;
const BPF_JMP: u16 = 0x05;
const BPF_JEQ: u16 = 0x10;
const BPF_K: u16 = 0x00;
const BPF_RET: u16 = 0x06;

// `linux/seccomp.h`.
const SECCOMP_SET_MODE_FILTER: libc::c_uint = 1;
const SECCOMP_GET_ACTION_AVAIL: libc::c_uint = 2;
const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;

// `struct seccomp_data` offsets: `nr` (int), `arch` (u32), `ip` (u64),
// `args[6]` (u64 each).
const DATA_NR: u32 = 0;
const DATA_ARCH: u32 = 4;
const DATA_ARGS: u32 = 16;

// `linux/audit.h`: EM_* | __AUDIT_ARCH_64BIT (0x8000_0000) |
// __AUDIT_ARCH_LE (0x4000_0000). Each build uses its own pair.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub(crate) const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub(crate) const AUDIT_ARCH_I386: u32 = 0x4000_0003;
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub(crate) const AUDIT_ARCH_AARCH64: u32 = 0xC000_00B7;
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub(crate) const AUDIT_ARCH_ARM: u32 = 0x4000_0028;

/// x32 syscalls are x86-64 numbers with this bit set.
const X32_SYSCALL_BIT: u32 = 0x4000_0000;

/// `socketcall(2)`'s call number for `socket` (`linux/net.h`).
const SYS_SOCKET_CALL: u32 = 1;

/// `io_uring_setup`, `_enter`, `_register`: the same numbers on every
/// architecture (unified table since Linux 5.1).
const IO_URING: [u32; 3] = [425, 426, 427];

/// One architecture's syscall numbers the filter acts on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ArchTable {
    pub audit_arch: u32,
    /// fold x32 numbers onto the native ones.
    pub x32: bool,
    pub socket: u32,
    pub socketcall: Option<u32>,
}

/// Tables for the build target: native first, then its compat ABI.
pub(crate) fn tables() -> &'static [ArchTable] {
    #[cfg(target_arch = "x86_64")]
    {
        const _: () = assert!(libc::SYS_socket == 41 && libc::SYS_io_uring_setup == 425);
        &[
            ArchTable {
                audit_arch: AUDIT_ARCH_X86_64,
                x32: true,
                socket: 41,
                socketcall: None,
            },
            ArchTable {
                audit_arch: AUDIT_ARCH_I386,
                x32: false,
                socket: 359,
                socketcall: Some(102),
            },
        ]
    }
    #[cfg(target_arch = "aarch64")]
    {
        const _: () = assert!(libc::SYS_socket == 198 && libc::SYS_io_uring_setup == 425);
        &[
            ArchTable {
                audit_arch: AUDIT_ARCH_AARCH64,
                x32: false,
                socket: 198,
                socketcall: None,
            },
            ArchTable {
                audit_arch: AUDIT_ARCH_ARM,
                x32: false,
                socket: 281,
                // OABI only; denying its `SYS_SOCKET` call costs nothing.
                socketcall: Some(102),
            },
        ]
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        &[]
    }
}

fn stmt(code: u16, k: u32) -> libc::sock_filter {
    libc::sock_filter {
        code,
        jt: 0,
        jf: 0,
        k,
    }
}

fn jeq(k: u32, jt: u8, jf: u8) -> libc::sock_filter {
    libc::sock_filter {
        code: BPF_JMP | BPF_JEQ | BPF_K,
        jt,
        jf,
        k,
    }
}

fn ret(action: u32) -> libc::sock_filter {
    stmt(BPF_RET | BPF_K, action)
}

/// Offset of the low 32 bits of `args[i]`.
fn arg_low(i: u32) -> u32 {
    let base = DATA_ARGS + 8 * i;
    if cfg!(target_endian = "little") {
        base
    } else {
        base + 4
    }
}

/// The filter program for `tables`.
pub(crate) fn program_for(tables: &[ArchTable]) -> Vec<libc::sock_filter> {
    let eacces = SECCOMP_RET_ERRNO | libc::EACCES as u32;
    let eperm = SECCOMP_RET_ERRNO | libc::EPERM as u32;
    let mut prog = vec![stmt(BPF_LD | BPF_W | BPF_ABS, DATA_ARCH)];
    for t in tables {
        let mut block = vec![stmt(BPF_LD | BPF_W | BPF_ABS, DATA_NR)];
        if t.x32 {
            block.push(stmt(BPF_ALU | BPF_AND | BPF_K, !X32_SYSCALL_BIT));
        }
        block.push(jeq(t.socket, 0, 1));
        block.push(ret(eacces));
        for nr in IO_URING {
            block.push(jeq(nr, 0, 1));
            block.push(ret(eperm));
        }
        if let Some(sc) = t.socketcall {
            block.push(jeq(sc, 0, 3));
            block.push(stmt(BPF_LD | BPF_W | BPF_ABS, arg_low(0)));
            block.push(jeq(SYS_SOCKET_CALL, 0, 1));
            block.push(ret(eacces));
        }
        block.push(ret(SECCOMP_RET_ALLOW));
        // Not this architecture: skip the block (the arch stays loaded in
        // the accumulator only until the block's first load).
        let skip = u8::try_from(block.len()).expect("filter block fits a jump");
        prog.push(jeq(t.audit_arch, 0, skip));
        prog.extend(block);
    }
    prog.push(ret(SECCOMP_RET_KILL_PROCESS));
    prog
}

/// The socket filter, built once.
fn program() -> &'static [libc::sock_filter] {
    static PROG: OnceLock<Vec<libc::sock_filter>> = OnceLock::new();
    PROG.get_or_init(|| program_for(tables()))
}

/// Whether this system can install the filter: a supported target and a
/// kernel with seccomp filters that can return an errno.
pub fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        if tables().is_empty() {
            return false;
        }
        // Every action the program returns must be known to the kernel.
        [
            SECCOMP_RET_ERRNO,
            SECCOMP_RET_ALLOW,
            SECCOMP_RET_KILL_PROCESS,
        ]
        .iter()
        .all(|action| {
            // SAFETY: SECCOMP_GET_ACTION_AVAIL only reads the u32 it is
            // given and changes nothing.
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_seccomp,
                    SECCOMP_GET_ACTION_AVAIL,
                    0u32,
                    action as *const u32,
                )
            };
            rc == 0
        })
    })
}

/// A handle to the built program that the `pre_exec` closure can carry.
#[derive(Clone, Copy)]
pub struct SocketFilter(&'static [libc::sock_filter]);

impl SocketFilter {
    /// The filter, or `None` where it is not [`available`].
    pub fn get() -> Option<Self> {
        available().then(|| SocketFilter(program()))
    }

    /// Runs in the forked child, before exec, after `no_new_privs`: one
    /// syscall, no allocation (the program lives in a static).
    pub fn install(self) -> io::Result<()> {
        let fprog = libc::sock_fprog {
            len: self.0.len() as libc::c_ushort,
            filter: self.0.as_ptr() as *mut libc::sock_filter,
        };
        // SAFETY: plain syscall between fork and exec; `fprog` points at a
        // static program the kernel copies.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                SECCOMP_SET_MODE_FILTER,
                0u32,
                &fprog as *const libc::sock_fprog,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny interpreter for the opcodes the filter uses, so the program
    /// can be checked for every architecture table without a kernel.
    fn run(prog: &[libc::sock_filter], arch: u32, nr: u32, arg0: u64) -> u32 {
        let mut data = [0u8; 64];
        data[0..4].copy_from_slice(&nr.to_ne_bytes());
        data[4..8].copy_from_slice(&arch.to_ne_bytes());
        data[16..24].copy_from_slice(&arg0.to_ne_bytes());
        let load = |off: u32| {
            let o = off as usize;
            u32::from_ne_bytes(data[o..o + 4].try_into().unwrap())
        };
        let mut acc = 0u32;
        let mut pc = 0usize;
        loop {
            let i = prog[pc];
            match i.code {
                c if c == BPF_LD | BPF_W | BPF_ABS => acc = load(i.k),
                c if c == BPF_ALU | BPF_AND | BPF_K => acc &= i.k,
                c if c == BPF_JMP | BPF_JEQ | BPF_K => {
                    let off = if acc == i.k { i.jt } else { i.jf };
                    pc += usize::from(off);
                }
                c if c == BPF_RET | BPF_K => return i.k,
                c => panic!("unexpected opcode {c:#x}"),
            }
            pc += 1;
        }
    }

    const X86: [ArchTable; 2] = [
        ArchTable {
            audit_arch: AUDIT_ARCH_X86_64,
            x32: true,
            socket: 41,
            socketcall: None,
        },
        ArchTable {
            audit_arch: AUDIT_ARCH_I386,
            x32: false,
            socket: 359,
            socketcall: Some(102),
        },
    ];

    const EACCES: u32 = SECCOMP_RET_ERRNO | libc::EACCES as u32;
    const EPERM: u32 = SECCOMP_RET_ERRNO | libc::EPERM as u32;

    #[test]
    fn socket_is_denied_on_every_known_abi_and_socketpair_passes() {
        let p = program_for(&X86);
        // 1 arch load + (1 + 11) x86-64 + (1 + 14) i386 + 1 kill.
        assert_eq!(p.len(), 29);
        // x86-64: socket(AF_UNIX / AF_INET / AF_INET6 / AF_NETLINK / AF_PACKET).
        for family in [1u64, 2, 10, 16, 17, 40] {
            assert_eq!(run(&p, AUDIT_ARCH_X86_64, 41, family), EACCES);
        }
        // x32 socket = 41 | 0x4000_0000.
        assert_eq!(run(&p, AUDIT_ARCH_X86_64, 41 | X32_SYSCALL_BIT, 2), EACCES);
        // socketpair (53), connect (42), read (0) pass.
        for nr in [53, 42, 0, 59] {
            assert_eq!(run(&p, AUDIT_ARCH_X86_64, nr, 1), SECCOMP_RET_ALLOW);
        }
        for nr in IO_URING {
            assert_eq!(run(&p, AUDIT_ARCH_X86_64, nr, 0), EPERM);
            assert_eq!(run(&p, AUDIT_ARCH_X86_64, nr | X32_SYSCALL_BIT, 0), EPERM);
            assert_eq!(run(&p, AUDIT_ARCH_I386, nr, 0), EPERM);
        }
        // i386: socket (359) denied; socketpair (360) passes.
        assert_eq!(run(&p, AUDIT_ARCH_I386, 359, 2), EACCES);
        assert_eq!(run(&p, AUDIT_ARCH_I386, 360, 1), SECCOMP_RET_ALLOW);
        // i386 x86-64's socket number (41 = dup there) is not confused.
        assert_eq!(run(&p, AUDIT_ARCH_I386, 41, 2), SECCOMP_RET_ALLOW);
        // socketcall(SYS_SOCKET) denied, socketcall(SYS_SOCKETPAIR = 8) passes.
        assert_eq!(run(&p, AUDIT_ARCH_I386, 102, 1), EACCES);
        assert_eq!(run(&p, AUDIT_ARCH_I386, 102, 8), SECCOMP_RET_ALLOW);
        // An unknown architecture is killed.
        assert_eq!(
            run(&p, AUDIT_ARCH_AARCH64, 198, 2),
            SECCOMP_RET_KILL_PROCESS
        );
    }

    #[test]
    fn the_build_target_has_a_table_on_supported_architectures() {
        let t = tables();
        if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
            assert_eq!(t.len(), 2);
            assert_eq!(t[0].socket as libc::c_long, libc::SYS_socket);
            let p = program();
            assert_eq!(run(p, t[0].audit_arch, t[0].socket, 1), EACCES);
            assert_eq!(run(p, t[1].audit_arch, t[1].socket, 1), EACCES);
        } else {
            assert!(t.is_empty());
            assert!(!available());
        }
    }
}

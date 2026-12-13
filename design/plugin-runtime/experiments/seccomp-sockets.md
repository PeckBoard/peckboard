# Experiment: `seccomp-sockets`

Card A6b, step 1. Question: for a program run under the plugin exec profile **without** `exec-network`, can a seccomp-BPF filter close what Landlock ABI 8 leaves open (see `landlock-net.md`): (b) UDP sends (Landlock needs ABI 10) and (c) connects to path-named Unix sockets (ABI 9), while TCP and abstract Unix sockets stay denied and the programs the owned plugins run keep working?

## The Box

Same as `landlock-net.md`: kernel `7.0.0-44-generic` x86_64, Landlock **ABI 8**. `seccomp(SECCOMP_GET_ACTION_AVAIL)` accepts `ERRNO`, `ALLOW` and `KILL_PROCESS`.

## The Filter

Hand-written classic BPF in `src/sandbox/seccomp.rs` (no new dependency; `libc` already carries `sock_filter` / `sock_fprog` / `SYS_seccomp`, so `cargo tree -e normal -i aws-lc-sys` is unchanged). Considered `seccompiler` (rust-vmm, Apache-2.0 / BSD-3-Clause): it would fit, but it is larger than the whole filter and supports the same few architectures, so the 29-instruction program (x86-64 build) is written out and checked by a small BPF interpreter in the unit tests instead.

- **Architecture check** first: `seccomp_data.arch` selects a table. x86-64 builds know `AUDIT_ARCH_X86_64` (x32 numbers folded onto x86-64's by masking `__X32_SYSCALL_BIT`) and `AUDIT_ARCH_I386` (`int 0x80`, 32-bit binaries); AArch64 builds know `AUDIT_ARCH_AARCH64` and `AUDIT_ARCH_ARM`. Any other value: `SECCOMP_RET_KILL_PROCESS`. Other targets: no filter, reporting unchanged.
- **`socket(2)`** fails with `EACCES` for **every** address family, not only `AF_INET`, `AF_INET6`, `AF_UNIX`, `AF_NETLINK`, `AF_PACKET`: other families also leave the box without IP (`AF_VSOCK` to the hypervisor, `AF_BLUETOOTH`, `AF_TIPC`, `AF_RDS`, `AF_CAN`, `AF_XDP`), and none of the probed programs needs one. Checking no argument also keeps the filter free of endianness and `int` truncation questions.
- **`socketcall(2)`** (i386 102; ARM OABI 102): call `SYS_SOCKET` (1) → `EACCES`; every other call (`SYS_SOCKETPAIR`, `send`, …) passes. The call number is a scalar argument, so BPF can read it.
- **`io_uring_setup` / `_enter` / `_register`** (425–427 on every ABI) → `EPERM`, as with `kernel.io_uring_disabled`: `IORING_OP_SOCKET` (5.19+) creates sockets without the `socket` syscall.
- **`socketpair(2)`** passes untouched.

Installed in the same `pre_exec` step as Landlock, after `landlock_restrict_self` (whose `prctl(PR_SET_NO_NEW_PRIVS)` the filter needs), with `seccomp(SECCOMP_SET_MODE_FILTER, 0, &prog)`; the program is built once in the parent (a static), so the child makes one syscall. Only for children without `exec-network` and only where Landlock lacks a network part (ABI < 10); on ABI ≥ 10 Landlock alone keeps the A6 behaviour (a program may use Unix sockets in its own writable locations).

## Method

`tests/plugin_exec_profile.rs` through `PluginManager` and the `echo` fixture, the same way as `landlock-net.md`; the path-named socket now lives in a directory the program **may read** (a read-only path grant), so only a socket rule can stop the connect:

```sh
flock /tmp/peckboard-verify.lock env CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
  cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_exec_profile -- --nocapture
```

Probe output without `exec-network` on this box (socket of the test in the read-only granted directory):

```text
tcp=denied:13
udp=denied:13
unix_path=denied:13
unix_abstract=denied:13
socketpair=ok
```

The UDP datagram did not arrive. All four now fail at `socket(2)` with `EACCES` (13); before, abstract Unix failed at `connect` with `EPERM` from Landlock. With `exec-network` (no filter installed) the same probe connects: `tcp=ok`, `udp=ok` (datagram arrived), `unix_path=ok`, `unix_abstract=ok`. `/proc/<pid>/status` shows `Seccomp_filters` one higher than the server's for a program without `exec-network` and equal with it; an agent / provider spawn (`SandboxedCommand`) shows the server's count and can still create `AF_UNIX` and UDP sockets.

### Programs the Owned Plugins Run

Under the filter (and the rest of the profile, no `exec-network`), all exit 0 with the expected output: `sh -c 'echo ok'`, `python3 -c 'print(1)'`, `curl --version`, `git status --porcelain` (shows the modified file) and `git log --format=%s` in a repository of the test.

### What Breaks

- Name-service lookups first try Unix sockets (nscd, systemd-userdb / `nss-systemd`, `nss-resolve`); those `socket` calls fail and glibc falls back to the files: `id -un` → `infra`, `getent passwd $(id -u)` → `infra`, `getent hosts localhost` → `127.0.0.1 localhost`. A user known only through sssd / LDAP or a host known only to a DNS server would not resolve, which does not matter without `exec-network`.
- A program cannot create **its own** Unix socket either (a local listener in its temp dir, Python `multiprocessing.Manager`, a private `ssh-agent`): on ABI ≥ 10, where no filter is installed, that still works inside the writable locations. None of the probed programs does this.
- Programs using `io_uring` get `EPERM` from `io_uring_setup` and must fall back (liburing / libuv do).

### Residual

`socketpair(2)` is left alone, as the card says. Its ends are connected to each other, but a **datagram** end can still address another datagram socket by path: `socketpair(AF_UNIX, SOCK_DGRAM)` then `sendto(path)` reaches a path-named datagram socket the program can name (by the kernel's `unix_dgram_connect`, `connect(path)` too; not probed). Probe: `pair_dgram_sendto_path=ok`, datagram arrived. A **stream** end cannot connect anywhere: `pair_stream_connect_path=denied:106` (`EISCONN`) against the test's stream listener, so stream services such as the Docker socket and ssh-agent stay closed. Reachable datagram sockets on a typical host are logging ones (`/dev/log`, `/run/systemd/journal/socket`): a program could write log lines. Closing it would mean refusing `socketpair` with `SOCK_DGRAM`; left for the coordinator to decide.

## Results

| Part                                     | Result on ABI 8 with the filter                                   |
| ---------------------------------------- | ----------------------------------------------------------------- |
| (b) UDP send                             | **demonstrated**: `socket` fails with `EACCES`, nothing arrives   |
| (c) path-named Unix socket, readable dir | **demonstrated**: `socket` fails with `EACCES`                    |
| abstract Unix socket                     | **demonstrated**: `socket` fails with `EACCES` (Landlock as well) |
| TCP                                      | **demonstrated**: `socket` fails with `EACCES` (Landlock as well) |
| `socketpair`                             | works                                                             |
| git, python3, sh, curl                   | work                                                              |

## Branch Taken

**Demonstrated.** The filter is part of the plugin exec profile for children without `exec-network` where the Landlock ABI is below 10 and seccomp is available. `peckboard::sandbox::plugin_exec::enforcement()` now names the mechanisms per part (`mechanisms: [landlock, seccomp]`) and has `socket_filter`; on this box `not_enforced_for(false)` is empty. Where seccomp cannot be applied (other architectures, a kernel without `SECCOMP_GET_ACTION_AVAIL`), reporting stays as in A6.

**Changed by the sandbox review** (`sandbox-review.md`, finding 1): the filter is now installed at **every** Landlock ABI for children without `exec-network`, because Landlock's network rules (even at ABI 10) cover only TCP and UDP ports, not SCTP / MPTCP (Landlock Erratum 1), ICMP "ping" sockets or non-IP families such as `AF_VSOCK`.

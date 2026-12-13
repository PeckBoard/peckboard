# Experiment: `landlock-net`

Card A6, step 1. Question: under the plugin exec profile, can a child process be kept from (a) connecting over TCP, (b) sending over UDP, (c) connecting to a path-named Unix socket outside its scope, (d) connecting to an abstract Unix socket, (e) reading `~/.ssh`? One result per part, on the build box.

## The Box

- Kernel: `Linux infra-01 7.0.0-44-generic #44-Ubuntu SMP PREEMPT_DYNAMIC Fri Nov 6 02:38:04 UTC 2026 x86_64`.
- Landlock ABI: **8** (`landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)`), errata bitmask 15. Probed with `python3 -I -c` and `ctypes` (`syscall(444, …)`), and again by the server through `peckboard::sandbox::abi()` (the test output below prints it).

## Which ABI Provides Each Part

From the kernel's Landlock documentation (`docs.kernel.org/userspace-api/landlock.html`, the compatibility switch in "Defining and enforcing a security policy") and the UAPI header (`include/uapi/linux/landlock.h`, read 2026-12-13):

| Part                                     | Landlock feature                                                                 | ABI |
| ---------------------------------------- | -------------------------------------------------------------------------------- | --- |
| (a) TCP connect / bind                   | `handled_access_net`: `LANDLOCK_ACCESS_NET_CONNECT_TCP`, `_BIND_TCP` (bits 1, 0) | 4   |
| (b) UDP send / bind                      | `LANDLOCK_ACCESS_NET_CONNECT_SEND_UDP`, `_BIND_UDP` (bits 3, 2)                  | 10  |
| (c) path-named Unix socket               | `LANDLOCK_ACCESS_FS_RESOLVE_UNIX` (bit 16): `connect(2)` / `sendmsg(2)` lookups  | 9   |
| (d) abstract Unix socket                 | `scoped`: `LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET` (bit 0)                          | 6   |
| (e) reading files outside the allow-list | filesystem rules (`LANDLOCK_ACCESS_FS_READ_FILE` / `_READ_DIR`)                  | 1   |

`RESOLVE_UNIX` and the abstract-socket scope only restrict sockets created **outside** the child's Landlock domain, which is what "outside its scope" means here. The profile grants `RESOLVE_UNIX` on its writable locations (temp directory, caller's folder, granted write paths), so a program may still use a socket it or a sibling created there.

## Method

`tests/plugin_exec_profile.rs` (server crate), through `PluginManager` with the `echo` fixture and a grant without `exec-network`: the fixture's MCP tool calls `exec-any` with `python3 -c <probe>`, which tries a TCP connect to a listener of the test, a UDP `sendto` to a socket of the test (the test also checks whether the datagram arrived), a connect to a path-named Unix socket in a directory outside the profile and a connect to an abstract socket the test bound. The same probe with `exec-network` granted is the positive control (all four connect). (e) is `ls "$HOME/.ssh"` (the real home, passed as an argument; the program's own `HOME` is its temp directory) in `a_program_reads_and_writes_only_inside_its_scope`.

```sh
flock /tmp/peckboard-verify.lock env CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
  cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_exec_profile -- --nocapture
```

Probe output without `exec-network` on this box:

```text
tcp=denied:13
udp=ok
unix_path=ok
unix_abstract=denied:1
```

With `exec-network`: `tcp=ok`, `udp=ok` (datagram arrived), `unix_path=ok`, `unix_abstract=ok`. Scope test: `list_ssh=no` (the home directory has a `~/.ssh`).

## Results

| Part                       | Result                                                         |
| -------------------------- | -------------------------------------------------------------- |
| (a) TCP                    | **demonstrated**: `connect` fails with `EACCES` (13)           |
| (b) UDP                    | **unsupported** on this box: needs ABI 10, kernel has 8        |
| (c) path-named Unix socket | **unsupported** on this box: needs ABI 9, kernel has 8         |
| (d) abstract Unix socket   | **demonstrated**: `connect` fails with `EPERM` (1)             |
| (e) reading `~/.ssh`       | **demonstrated**: `ls ~/.ssh` fails (no rule for the home dir) |

## Branch Taken

As the plan says, the profile adds each part where the ABI allows and reports the others: `peckboard::sandbox::plugin_exec::enforcement()` lists every part with `enforced` and its ABI; on this box `not_enforced()` is `[path-unix-sockets, udp]` (for a plugin without `exec-network`). The grants API (A7) and consent (A8) show these as "not enforced on this system". The tests skip (b) and (c) with a printed notice here and assert them on a kernel with ABI ≥ 10. A seccomp filter could deny `socket(AF_UNIX)` / UDP on older kernels, but it would also break programs that use sockets internally and needs `io_uring` closed as well; that is out of scope for A6 and not done.

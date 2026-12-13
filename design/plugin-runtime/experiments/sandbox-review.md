# Sandbox Review: Plugin Exec Profile, Socket Filter and Path Functions

Adversarial review of commits `8de19636` (A6), `874465d6` (A6 review) and `68eb472c` (A6b) on `feat/plugin-runtime`: `src/sandbox/plugin_exec.rs`, `src/sandbox/seccomp.rs`, `src/sandbox/linux.rs`, `src/sandbox/policy.rs`, `src/plugin/api/plugin_exec.rs`, `src/plugin/api/paths.rs` (+ `src/service/fs_jail.rs`, `peckboard-plugin-runtime/src/paths.rs`) and `tests/plugin_exec_profile.rs`.

The promise checked: a program run by a plugin **without** `exec-network` cannot reach the network or local daemons; reads only system locations, the caller's folder and granted paths (whole home only with `exec-home-read`); writes only its temp dir, the caller's folder and granted write paths; does not see the user's custom variables without `exec-user-env`; what cannot be enforced is reported; without a sandbox exec is refused unless the grant carries "allow unsandboxed".

## The Box and Sources

- Kernel `7.0.0-44-generic` x86_64, Landlock ABI 8, LSMs `lockdown,capability,landlock,yama,apparmor,bpf,ima,evm`.
- `kernel.yama.ptrace_scope=1`, `net.ipv4.ping_group_range=0 2147483647` (every user may open ICMP "ping" sockets), `kernel.apparmor_restrict_unprivileged_userns=1`, `kernel.io_uring_disabled=0`, `dev.tty.legacy_tiocsti=0`, `fs.protected_hardlinks=1`.
- Primary documentation read on 2026-12-13: docs.kernel.org `userspace-api/landlock.html` (ABI table: TCP v4, `IOCTL_DEV` v5, scopes v6, `RESOLVE_UNIX` v9, UDP v10; "Ptrace restrictions"; "IPC scoping"; "Special filesystems"; "Erratum 1: TCP socket identification"), man7.org `seccomp(2)` (`__X32_SYSCALL_BIT`, architecture check, inheritance across `fork` / `execve`).

## Summary of Findings

| #   | Finding                                                                                                  | Severity | State                    |
| --- | -------------------------------------------------------------------------------------------------------- | -------- | ------------------------ |
| 1   | Socket filter dropped at Landlock ABI ≥ 10: SCTP / MPTCP, ICMP, `AF_VSOCK`, Bluetooth, TIPC reach out    | high     | fixed                    |
| 2   | A directory on the server's `PATH` inside a writable root: a planted `git` runs outside the profile      | high     | fixed                    |
| 3   | The whole `/dev` tree readable and writable: `/dev/shm`, user terminals, sound / video devices           | medium   | fixed                    |
| 16  | Descriptors the server holds without `O_CLOEXEC` are inherited by the program (Landlock bypass)          | medium   | fixed                    |
| 4   | `read-path` / `write-path`: symlink swap of a directory between the check and the open                   | medium   | fixed (Linux ≥ 5.6)      |
| 6   | A `setsid` child leaves the process group and outlives the call                                          | medium   | fixed (A6c)              |
| 7   | Declared `exec.env` names: any server variable readable; base names and loader variables injectable      | medium   | fixed (A6c)              |
| 8   | Caller folder = home or `/`: shell start-up files and autostart entries writable                         | medium   | fixed (A6c)              |
| 9   | `write-path` through a hard link to a file outside the prefix                                            | low      | fixed (defence in depth) |
| 10  | `socketpair(AF_UNIX, SOCK_DGRAM)` end can `connect` / `sendto` any path-named datagram socket            | low      | fixed (A6c)              |
| 11  | `/proc/<pid>/cmdline` (and other non-ptrace files) of every process readable; `/sys` readable            | low      | accepted, reported (A6c) |
| 12  | `exec-home-read` still exposes credential stores other than `~/.ssh` (`~/.aws`, `~/.config/gh`, …)       | low      | accepted, reported (A6c) |
| 13  | `LANDLOCK_ACCESS_FS_IOCTL_DEV` (ABI 5) not handled                                                       | low      | fixed (A6c)              |
| 14  | Reporting: no part for "other socket families"; ABI ≥ 10 without seccomp would report the network closed | low      | fixed (A6c)              |
| 14  | Reporting: no part for "other socket families"; ABI ≥ 10 without seccomp would report the network closed | low      | open                     |
| 15  | No test for the refusal without a sandbox                                                                | low      | fixed (unit test)        |

No way out was found on this box with the A6b code as committed except finding 2 (needs a folder or write grant containing a `PATH` directory), finding 3 (`/dev/shm` contents, terminals), finding 16 (any descriptor the server holds without close-on-exec, observed with the test harness's `flock` descriptor) and finding 4 (needs a concurrently running program in the prefix, which finding 6 makes easy; confirmed: a `setsid` child stays alive after the call). Finding 1 is latent here (ABI 8 installs the filter) and real on any kernel with ABI ≥ 10.

## 1. Seccomp Filter

Verified (code `src/sandbox/seccomp.rs`, unit interpreter tests, probes):

- **Architecture check.** First instruction loads `seccomp_data.arch`; x86-64 and i386 tables (AArch64 / ARM on that target), anything else `SECCOMP_RET_KILL_PROCESS`. Correct per `seccomp(2)`.
- **x32.** The x86-64 block masks `__X32_SYSCALL_BIT` before comparing; since the filter is a deny-list, folding is the safe direction (`seccomp(2)`: a deny-list must also match the numbers with the bit set). Unit test checks `41 | 0x4000_0000`.
- **32-bit compat.** i386 `socket` (359) and `socketcall(SYS_SOCKET)` (102, arg0 = 1) → `EACCES`; i386 `41` (`dup`) not confused. `int 0x80` from a 64-bit process is reported with `AUDIT_ARCH_I386`, so it hits the i386 block. Not probed with real `int 0x80` (no assembler in the probe set); covered by the interpreter test.
- **`io_uring`.** `io_uring_setup` / `_enter` / `_register` → `EPERM` on every table. Probe through `ctypes`: `io_uring_setup=denied:1`.
- **Families.** Deny-all on `socket(2)` (not a family deny-list), so `AF_ALG`, `AF_VSOCK`, `AF_BLUETOOTH`, `AF_TIPC`, `AF_PACKET`, `AF_NETLINK`, SCTP, MPTCP and ICMP all fail with `EACCES`. Probe `review_other_socket_families_and_io_uring_are_refused_without_exec_network`.
- **Inherited descriptors.** Rust's `std` opens everything `O_CLOEXEC`, but a descriptor the server inherited from its launcher, or one a C library opened without the flag, was passed on: the first probe run listed `3->/tmp/peckboard-verify.lock` (the `flock` wrapper's lock) in the child's `/proc/self/fd`. Landlock checks opens and the filter checks `socket(2)`, so an inherited descriptor on a file outside the scope, or a socket, is a way around both. Finding 16, fixed: the last `pre_exec` step marks every descriptor from 3 up close-on-exec (`close_range(3, ~0, CLOSE_RANGE_CLOEXEC)`, Linux 5.11; `fcntl` loop on older kernels). Probe: the test opens `outside/secret` without `O_CLOEXEC` before the call; `inherited_fd=no`, and no `socket:` or `outside/secret` entry in the child's descriptor list.
- **SCM_RIGHTS.** Needs a Unix socket connected to a peer that sends descriptors; without `socket(2)` the only source is a `socketpair` (its own peer) or a datagram reconnect (finding 10: logging daemons do not send descriptors).
- **User namespaces.** Probe `userns_net=no`: `unshare -r -n` fails here (AppArmor's unprivileged user namespace restriction). Where it succeeds, a new user + network namespace starts with only a down loopback (no route out), the Landlock domain and the seccomp filter stay attached to the task, and abstract sockets are per network namespace.
- **`ptrace` / `process_vm_writev` / `pidfd_getfd` / `/proc/<pid>/{environ,fd/N,mem,root}`** of the server or an agent: refused by Landlock's implicit ptrace restriction (the tracee must be in a sub-domain of the tracer; the server is in none), plus Yama scope 1. Probe: `server_environ=no`, `server_fd_follow=no` (`readlink /proc/<server>/fd/N`), `server_root=no`, `server_mem=no`. Listing `/proc/<server>/fd` works (`server_fd_list=yes`: descriptor numbers only, the directory is the user's, mode 0500), part of finding 11.
- **Ordering and inheritance.** `pre_exec`: `prctl(PR_SET_NO_NEW_PRIVS)` → `landlock_restrict_self` → `seccomp(SET_MODE_FILTER)`, in the single-threaded child after `fork`, so `SECCOMP_FILTER_FLAG_TSYNC` is not needed. Filters are inherited by children and kept across `execve` (`seccomp(2)`); the probe's nested `sh -c` and the `setsid` survivor (finding 6) show `NoNewPrivs: 1` and `Seccomp: 2`. Any error in `pre_exec` makes `spawn` fail (fail-closed): no silent fall-through.

### Finding 1 (High, Fixed): Filter Dropped at Landlock ABI ≥ 10

`socket_filter_needed(abi)` returned `false` from ABI 10, on the reasoning that Landlock then covers TCP, UDP and both kinds of Unix sockets. Landlock's network rules cover TCP and UDP ports only. The kernel documentation's Erratum 1 says explicitly that SCTP, MPTCP and SMC are **not** subject to the TCP rights; ICMP datagram sockets are not UDP; `AF_VSOCK` (to the hypervisor), `AF_BLUETOOTH`, `AF_TIPC`, `AF_RDS` are not IP at all. On this distribution every user may open ICMP sockets (`ping_group_range`), so on an ABI-10 kernel a program without `exec-network` could exfiltrate over ICMP echo or SCTP while `not_enforced` reported nothing.

Fix: `socket_filter_needed` is `true` at every ABI (`src/sandbox/plugin_exec.rs`); unit test `the_socket_filter_covers_the_network_parts_landlock_lacks` now expects the filter at ABI 10; the new integration probe asserts `EACCES` for ICMP, SCTP, MPTCP, VSOCK, TIPC, ALG, netlink, packet and Bluetooth. Cost: on ABI ≥ 10 a program can no longer create its own Unix sockets in its writable locations (as already on ABI < 10, where everything was tested). If that is needed later: on ABI ≥ 10 install an allow-list filter instead (allow `AF_UNIX`; `AF_INET` / `AF_INET6` only with `SOCK_STREAM` + protocol 0 / 6 and `SOCK_DGRAM` + protocol 0 / 17, so Landlock's port rules apply; deny the rest).

## 2. Landlock Rule Set

Verified (`src/sandbox/linux.rs`, `plan_rules`):

- Handled filesystem rights: all ABI-1 rights, `REFER` (ABI 2), `TRUNCATE` (ABI 3), `RESOLVE_UNIX` (ABI 9, with `deny_network`). `ReadWrite` = everything handled (including `REFER`, so renames stay between writable roots). Hard links from a read-only area into a writable one are refused (no `REFER` on the source; on ABI 1 reparenting is always refused).
- Readable system locations: `/usr`, `/bin`, `/sbin`, `/lib*`, `/etc`, `/opt`, `/nix`, `/snap`, `/proc`, `/sys`, `/run/systemd/resolve`. Not readable (probe): `/tmp`, `/run/user/<uid>`, the data dir, `~/.ssh`, `~/.config` (home not readable without `exec-home-read`), `~/.cargo`. `/var/run` → `/run`, not readable.
- Signals: `LANDLOCK_SCOPE_SIGNAL` at ABI ≥ 6; probe `signal_server=no`.
- Symlinks in the caller's folder pointing out: Landlock checks the target's real location, and `plan_allow` gives symlinks no rule, so a link to `~/.ssh` gives nothing.
- Private temp dir: `<data>/plugin-exec/tmp/<plugin>-<call>-<n>`, mode `0700`, plugin ids are `[a-z0-9-]`; the only path inside the data dir that gets a rule.
- Caller folder `/` or home: see finding 8.

### Finding 2 (High, Fixed): Writable `PATH` Directories

Programs are resolved on the server's `PATH`, and so are `git`, the provider CLIs and every other program the server or an agent starts. If a writable root (the caller's folder, a write grant) is or contains a directory on that `PATH` (`~/.local/bin`, `~/bin`, `~/.cargo/bin` when the folder is the home directory; a project's `bin` on `PATH`), a program could plant `git` there and the server would run it with the agent sandbox's rights (network, whole filesystem minus the data dir) or with none. The only protected file was the server binary.

Fix: `plan_rules_on_path` treats the server binary and every absolute `PATH` directory alike: inside a writable root it is carved out read-only; a writable root that is one of them becomes read-only. Unit test `directories_on_the_server_path_are_never_writable`.

### Finding 3 (Medium, Fixed): `/dev`

`/dev` was granted `Devices` (read, write, truncate on everything existing below it) and `IOCTL_DEV` was not handled. That opened existing files in `/dev/shm` (shared memory of the user's browsers, sound server, Playwright), `/dev/pts/*` and `/dev/tty` (writing into the user's terminals; with `dev.tty.legacy_tiocsti=1`, as on older kernels, `TIOCSTI` injects keystrokes into the user's shell: a full escape), and on a desktop seat `/dev/snd/*` and `/dev/video*` (microphone, camera).

Fix: only `DEVICE_NODES` (`/dev/null`, `/dev/zero`, `/dev/full`, `/dev/random`, `/dev/urandom`) are granted. `/dev/stdout` and `/dev/fd/N` keep working (symlinks to `/proc/self/fd`, whose pipes Landlock does not restrict). Probe asserts `shm_read=no`, `shm_write=no`, `shm_create=no` and the file unchanged. The programs probe (`sh`, `python3`, `curl`, `git status`, `git log`) still passes.

## 3. Environment

Verified (`base_env`, `command`, `plugin_exec::run`): base set `PATH` (server's), `HOME` (temp dir unless `exec-home-read`), `TMPDIR` / `TMP` / `TEMP`, `LANG`, `LC_ALL`, `LC_CTYPE`, `TZ`, `USER`, `LOGNAME`, `TERM=dumb`, `PECKBOARD_PLUGIN_SANDBOX`; reserved names (`TMPDIR`, `TMP`, `TEMP`, the sandbox variable) cannot be overridden. `SSH_AUTH_SOCK`, proxies and tokens of the server are not passed unless declared. User custom variables only with `exec-user-env` (existing test `user_environment_needs_exec_user_env`).

### Finding 7 (Medium, Fixed in A6c): Declared Names

`exec.env` accepts any identifier (`valid_env_name`), and for a declared name without a value in the request the **server's** value is copied (`std::env::var(k)`). So:

- a plugin that declares `ANTHROPIC_API_KEY`, `GITHUB_TOKEN`, `AWS_SECRET_ACCESS_KEY` (anything in the server's environment) and runs a program that prints it gets the value; output masking covers only the user's stored secrets;
- a declared name may shadow `HOME` and `PATH` (probe `review_declared_env_names_can_shadow_base_variables`: `home=/plugin-home`) and inject `LD_PRELOAD`, `LD_LIBRARY_PATH`, `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_n`, `GIT_SSH_COMMAND`, `PYTHONPATH`, `NODE_OPTIONS`, `BASH_ENV`: a plugin granted `exec` for one named program then runs arbitrary code (still inside the sandbox). `exec` becomes `exec-any`.

Recommended change: in manifest validation (`peckboard-plugin-sdk/manifest/src/manifest.rs`) refuse the base and reserved names and loader / interpreter prefixes (`LD_`, `DYLD_`, `GIT_`, `PYTHON`, `PERL5`, `RUBY`, `NODE_OPTIONS`, `BASH_ENV`, `ENV`, `SHELLOPTS`, `PS4`, `IFS`); and stop copying declared names from the server's environment (take values only from the request, or from user variables the grant names), or show the names on the consent screen as "reads these server variables".

## 4. Program Resolution

Verified: `valid_program_name` refuses `/`, `\` and whitespace; `.` / `..` cannot resolve (`is_executable` needs a regular file); the manifest's `exec.programs` are `[A-Za-z0-9._+-]` without a leading dot. Resolution uses only the server's `PATH` (A6 review fix; unit test `a_plugin_path_does_not_choose_the_program`); argv[0] is the resolved path. Symlinked binaries in the caller's folder matter only if the folder is on `PATH` (now read-only, finding 2). A program allowed by name that runs others (`git -c core.sshCommand=…`, `core.fsmonitor`, `core.pager`, repository hooks, `GIT_DIR`) runs them under the same Landlock domain, `no_new_privs` and filter: probe `nested_read_outside=no`, `nested_write_outside=no`. The server's own git runs (`sandbox::git_command`) pin `core.hooksPath=/dev/null`, `core.fsmonitor=false` and `GIT_CONFIG_NOSYSTEM=1`, so a `.git/config` planted in the caller's folder does not run in the server.

## 5. Path Functions

### Finding 4 (Medium, Fixed): Directory Swap Between Check and Open

The guard resolves the path and `fs_jail` canonicalizes it again, but the file was then opened **by path** (`std::fs::read`, `OpenOptions::open` with `O_NOFOLLOW` on the last component only). A program with write access to the same prefix (a concurrent `exec`, or a `setsid` survivor, finding 6) can swap a directory for a symlink to `~/.ssh` after the check: `read-path` returns the private key, `write-path` writes outside the grant.

Fix: `open_beneath` opens with `openat2(dirfd(prefix), rel, RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS)` plus `O_NOFOLLOW | O_NONBLOCK`; the opened descriptor is checked with `fstat`. Unit test `the_open_stays_beneath_the_prefix_and_never_blocks` (`EXDEV` for the swapped directory, read and write). Fallback by path remains on kernels without `openat2` (< 5.6) and on other systems. Still racy (low): `create_dirs` uses `create_dir_all` by path before the check, and `list-path` canonicalizes then lists by path (names and sizes only).

### Finding 5 (Medium, Fixed): Whole-File Read and FIFOs

`read-path` did `std::fs::read` of the whole file and then sliced to 1 MiB: any large (or sparse) file in a granted prefix filled the server's memory. A FIFO swapped in after the metadata check blocked a blocking-pool thread forever. Fix: the read is `take(MAX_READ_BYTES)` on the opened descriptor, `size` comes from `fstat`, the open is non-blocking and non-regular files are refused. Unit test `a_huge_file_is_read_only_up_to_the_cap` (8 GiB sparse file, 1 MiB returned, under 5 s).

### Finding 9 (Low, Fixed): Hard Links

`write-path` wrote through a file with several links. A sandboxed program cannot create such a link to a file outside (Landlock `REFER`), but an unsandboxed (opt-in) program or the user could. Fix: `nlink > 1` is refused, and truncation happens only after the checks (unit test).

Non-UTF-8 names: requests are JSON strings, so names that are not UTF-8 cannot be addressed; listings show them lossily. Device files: refused (not a regular file).

## 6. Cancellation

Verified: own process group (`process_group(0)`), `SIGKILL` to the group on exit, timeout, cancellation and drop (`GroupKill` declared after `child`, so the leader is unreaped while the group is killed), `kill_on_drop`, temp dir removed (retry once on drop). Existing test `a_program_is_gone_within_two_seconds_of_the_call_deadline`.

### Finding 6 (Medium, Fixed in A6c): `setsid` Escapes the Group Kill

A child that calls `setsid` (or `setpgid`) is no longer in the group. Probe `review_a_setsid_child_outlives_the_call_but_stays_confined` (`setsid sleep 30 &`, parent waits 1 s so `setsid()` runs before the group kill): `child … alive after the call: true`, still with `NoNewPrivs: 1` and `Seccomp: 2` (the probe asserts both, then kills it). It keeps the call's rights (caller folder, write grants) after the call, can race the path functions (finding 4), and can keep the temp dir from being removed. (The first probe version, without the wait, saw the child killed: the group kill raced `setsid()`.)

Recommended change: one cgroup v2 per call (a child cgroup of the server's delegated cgroup, or `systemd-run --user --scope`), killed with `cgroup.kill`; or, cheaper, deny `setsid`, `setpgid` (to another group) and `ioctl(TIOCSCTTY)` in a seccomp filter installed for every plugin program (with or without `exec-network`), returning `EPERM`.

## 7. Not Enforced and Unsandboxed

Verified: `enforcement()` reports parts per mechanism; `command` builds the ruleset and filter in the parent and any failure in `pre_exec` aborts the spawn. Without Landlock, `command` refuses unless `grant.allow_unsandboxed` (`Grant::full` sets it `false`). There was no test of the refusal; the decision is now `confinement_for(abi, allow_unsandboxed)` with unit test `without_a_sandbox_programs_are_refused_unless_allowed_unsandboxed` (finding 15).

### Finding 14 (Low, Fixed in A6c): Reporting

The parts do not include "other socket families". On a system with ABI ≥ 10 and no seccomp (non-x86-64 / AArch64 builds), `not_enforced` would be empty although SCTP, ICMP and VSOCK are open. Recommended change: a part `other-sockets` enforced only by `Mechanism::Seccomp`.

## 8. Other Weaknesses

- **Finding 8 (Medium, Fixed in A6c).** The caller's folder is writable whole. When the folder is the home directory (or `/`), `~/.bashrc`, `~/.profile`, `~/.zshrc`, `~/.config/autostart`, `~/.config/systemd/user` are writable: code runs unsandboxed at the next login. In any project folder, `.envrc`, `.vscode/tasks.json`, `Makefile`, `package.json` scripts and `.git/hooks` run when the user (not the server) next works there. Recommended change: carve shell start-up files and autostart directories read-only whenever a writable root contains the home directory (the same mechanism as finding 2), and refuse plugin exec, or make the folder read-only, when the folder is `/` or the home directory.
- **Finding 11 (Low, Accepted in A6c).** `/proc` is readable: `/proc/<pid>/cmdline`, `status`, `stat` of every process (probe `server_cmdline=yes`), and the descriptor numbers in `/proc/<pid>/fd` (`server_fd_list=yes`; following them is refused). Arguments of agents and tools can carry paths and occasionally tokens. Landlock cannot grant "own `/proc/<pid>`" only (a rule on `/proc/self` pins the server's pid). Accept and document, or mount-namespace a private `/proc` (not available unprivileged with AppArmor userns restriction). `/sys` is readable (hardware and kernel information only).
- **Finding 12 (Low, Accepted in A6c).** `exec-home-read` denies `~/.ssh` and Peckboard's own config but leaves `~/.aws`, `~/.config/gh`, `~/.docker/config.json`, `~/.netrc`, `~/.git-credentials`, `~/.kube`, `~/.gnupg`, `~/.claude`, `~/.codex`, browser profiles readable. Recommended change: extend the denied list (path grants can still name them).
- **Finding 13 (Low, Fixed in A6c).** Handle `LANDLOCK_ACCESS_FS_IOCTL_DEV` at ABI ≥ 5 and grant it on no rule; harmless after finding 3, but closes the class.

The integration tests run the probes in the sandboxed child through `PluginManager` and the `echo` fixture, so they fail if the rules or the filter are not installed (for example `read_outside=no`, `tcp=denied:13`, `Seccomp_filters` count). What they did not cover before this review: the server process through `/proc`, inherited descriptors, `/dev`, socket families other than TCP / UDP / Unix, `io_uring`, `setsid`, path races, the refusal without a sandbox. Added by this review:

- `tests/plugin_exec_profile.rs`: `review_a_program_cannot_reach_the_server_process_or_shared_locations`, `review_other_socket_families_and_io_uring_are_refused_without_exec_network`, `review_a_setsid_child_outlives_the_call_but_stays_confined` and `review_declared_env_names_can_shadow_base_variables` (the last two replaced by A6c's regression tests, see "A6c: Resolution").
- `src/sandbox/plugin_exec.rs`: `directories_on_the_server_path_are_never_writable`, `without_a_sandbox_programs_are_refused_unless_allowed_unsandboxed`; updated `the_socket_filter_covers_the_network_parts_landlock_lacks`.
- `src/plugin/api/paths.rs`: `a_huge_file_is_read_only_up_to_the_cap`, `the_open_stays_beneath_the_prefix_and_never_blocks`.

Results: see "Test Runs" below.

## Test Runs

Both on this box (ABI 8, seccomp available), through `flock /tmp/peckboard-verify.lock env CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`:

- `cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib -- sandbox:: plugin::api::paths --test-threads=1`: **28 passed, 0 failed** (first run 27 / 1: the FIFO test kept its own reader open; test fixed).
- `cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_exec_profile -- --nocapture --test-threads=1`: **13 passed, 0 failed**. The first run, before the descriptor fix, failed the new process probe and showed `3->/tmp/peckboard-verify.lock` inherited by the program (finding 16).

Probe output after the fixes (process and shared locations):

```text
server_environ=no
server_fd_list=yes
server_fd_follow=no
inherited_fd=no
server_root=no
server_mem=no
server_cmdline=yes
signal_server=no
list_tmp=no
list_run_user=no
nested_read_outside=no
nested_write_outside=no
shm_read=no
shm_write=no
shm_create=no
userns_net=no
fds=0->/dev/null 1->pipe:[…] 2->pipe:[…] 3->
```

Other families: `icmp_ping`, `sctp`, `mptcp`, `vsock`, `tipc`, `alg`, `netlink`, `packet`, `bluetooth` all `denied:13`; `io_uring_setup=denied:1`; `pair_dgram_connect_path=ok` (datagram arrived: finding 10). `setsid` probe: `alive after the call: true` (finding 6). Declared env: `home=/plugin-home path=/plugin-bin` (finding 7). The A6 / A6b tests (network probes, programs still working, scope, deadline) pass unchanged.

## A6c: Resolution of Findings 6, 7, 8, 10, 11, 12, 13, 14

Coordinator decisions applied on `feat/plugin-runtime` (card A6c). Sources checked on 2026-12-13: the kernel UAPI header `include/uapi/linux/landlock.h` (`LANDLOCK_ACCESS_FS_IOCTL_DEV` = `1 << 15`, ABI 5; "whether an opened file can be … used with `ioctl(2)` is determined during `open(2)`"), the kernel's `arch/x86/entry/syscalls/syscall_32.tbl` (i386 `setpgid` 57, `setsid` 66), `libc` constants for the native numbers (compile-time asserts), `seccomp(2)` (filters stack; the most restrictive result wins).

| #   | State              | What changed                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Regression test                                                                                                                                                                                                                     |
| --- | ------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 6   | fixed              | `src/sandbox/seccomp.rs`: process rules `setsid` / `setpgid` → `EPERM` (x86-64 + x32, i386, AArch64, ARM). Without `exec-network` they are part of the one filter with the socket rules; with `exec-network` a small process-only filter is installed (`ExecFilter::get(network)`). `std` calls `setpgid` for `process_group(0)` before the `pre_exec` hooks, so the spawn is unaffected. The group kill on completion / deadline / cancellation stays. No other route out of the group exists (only `setsid` / `setpgid` change it; a double fork stays in the group), so no `/proc` walk was added. New part `process-group` (seccomp only). | unit `seccomp::tests::setsid_and_setpgid_are_refused_with_and_without_exec_network`; integration `a_setsid_child_is_refused_and_gone_within_two_seconds_of_the_deadline` (both grants)                                              |
| 7   | fixed              | `src/plugin/api/plugin_exec.rs`: nothing is copied from the server's environment; a program gets the base set, the request's own name=value pairs (names still declared in `exec.env`) and the user's variables with `exec-user-env`. `sandbox::plugin_exec::env_name_refused` (case-insensitive deny-list from the card) refuses a plugin-supplied name with an error and an audit entry before anything starts. Request shape unchanged: no SDK or WIT change.                                                                                                                                                                               | unit `plugin_environment_names_on_the_deny_list_are_refused`; integration `plugin_env_names_never_get_server_values_and_denied_names_are_refused` (server value not seen, deny-listed names refused even when declared, audit rows) |
| 8   | fixed              | `sandbox::plugin_exec::check_writable_roots`: the caller's folder or a write path that is `/`, the home directory or an ancestor of it (canonicalized, symlinks followed) is refused with an error naming it and an audit entry, unless the grant carries `allow_unsandboxed`. Also checked inside `command`.                                                                                                                                                                                                                                                                                                                                  | unit `a_writable_root_at_or_above_home_is_refused`; integration `a_folder_or_write_grant_at_or_above_home_is_refused_and_audited`                                                                                                   |
| 10  | fixed              | Socket rules: `socketpair` only for `AF_UNIX` with `SOCK_STREAM` / `SOCK_SEQPACKET` (flags allowed); everything else `EACCES`. `AF_UNIX` `SOCK_RAW` is a datagram socket in the kernel (`unix_create`), so an allow-list, not a `SOCK_DGRAM` deny. Other families (`AF_TIPC` has `socketpair`) refused. i386 `socketcall(SYS_SOCKETPAIR)` refused whole (arguments in memory). Probe: `pair_seqpacket=ok`, `pair_stream=ok`, `pair_dgram=denied:13`, `pair_raw=denied:13`, `pair_dgram_connect_path=denied:13`, `devlog=denied:13`, datagram did not arrive; `sh`, `python3`, `git`, `curl --version` still run.                               | unit `socket_is_denied_on_every_known_abi_and_only_stream_pairs_pass`; integration `review_other_socket_families_and_io_uring_are_refused_without_exec_network`, `the_programs_plugins_run_still_work_without_exec_network`         |
| 11  | accepted, reported | `sandbox::plugin_exec::Limit::ProcessList`, in `GET /api/plugins` `enforcement.limits` for every plugin that runs programs: "programs can see the list of running processes and the command line of every program you run, including any passwords or tokens written on a command line".                                                                                                                                                                                                                                                                                                                                                       | unit `accepted_limits_are_described_in_plain_words`; integration `plugin_grants::the_catalog_lists_legacy_files_and_enforcement_gaps`                                                                                               |
| 12  | accepted, reported | `Limit::HomeRead` (only when `exec-home-read` is requested / granted): "with home-directory reading, programs can read your whole home directory, including saved credentials such as cloud, GitHub, Docker and Kubernetes logins, GPG keys and browser profiles (only ~/.ssh and the Peckboard and Tailscale settings stay hidden)".                                                                                                                                                                                                                                                                                                          | as 11                                                                                                                                                                                                                               |
| 13  | fixed              | `src/sandbox/linux.rs`: `Extra::deny_device_ioctl` handles `IOCTL_DEV` at ABI ≥ 5 and no rule grants it (not even read-write ones). Only the plugin exec profile sets it; the agent sandbox's ruleset is unchanged. Stdio opened before the restriction is unaffected.                                                                                                                                                                                                                                                                                                                                                                         | unit `sandbox::linux::tests::device_ioctl_is_handled_but_granted_on_no_rule`; integration `device_ioctls_are_refused_where_landlock_handles_them` (`TCGETS` on `/dev/null` → `EACCES`, read still works)                            |
| 14  | fixed              | New part `other-sockets` (network, no Landlock ABI, `min_abi` 0 = seccomp only) and `process-group` (not network, seccomp only); `Enforcement.process_filter`. ABI 10 without seccomp now reports both as not enforced.                                                                                                                                                                                                                                                                                                                                                                                                                        | unit `without_seccomp_other_sockets_and_the_process_group_are_reported_open`, `parts_follow_the_kernel_abi`, `the_socket_filter_covers_the_network_parts_landlock_lacks`                                                            |

Every refusal above is recorded in `plugin_audit` as `outcome: denied` with the import (`exec#exec` / `exec#exec-any`) and the reason as detail; the program is not started.

### A6c Test Runs

Box: kernel `7.0.0-44-generic`, Landlock ABI 8, seccomp available.

- `cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib -- sandbox:: plugin::`: 174 passed, 1 failed: `plugin::manager::tests::no_host_operation_dispatches_a_hook_synchronously`, the known load-timing test (A6b handoff); green alone (1 passed).
- `cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_exec_profile -- --nocapture --test-threads=1`: **15 passed, 0 failed**. Probe lines: `setsid probe (network=false): setsid=denied:1 setpgid=denied:1`, same for `network=true`; socket probe as in the table under 10.

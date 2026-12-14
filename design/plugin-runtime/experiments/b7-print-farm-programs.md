# Experiment: Print Farm's Programs Under the Plugin Exec Profile (B7)

Question: which of the programs print-farm 0.3.0 ran through `exec_any` (`sh` scripts around `curl`, `orca-slicer`, `xvfb-run`, `python3`, coreutils, detached `nohup` jobs) still work for a component plugin, and what must change.

Method: the runtime's `echo-fixture` component (requests every capability), installed on a scratch server from `.tooling/bin/peckboard-1ccd1d7b` with the smoke harness, granted only `exec.any`, `exec-network`, `paths` (or `exec-home-read`), calling `exec#exec-any` / `paths#*` directly. Probes: `.scratch/b7/exp-exec{,2,3,4}.mjs` (not committed). Box: Linux 7.0, Landlock ABI 8, seccomp available; OrcaSlicer 2.4.2 installed by App Manager (`~/.local/bin/orca-slicer` wrapper → `$HOME/.local/share/orca-slicer/AppRun`).

## Results

| Probe                                                                                   | Result                                                                                                                                  |
| --------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| Environment                                                                             | `HOME` = the call's temp dir under `<data>/plugin-exec/tmp/…` (no `exec-home-read`); `/tmp` not writable (`touch` → EACCES)             |
| `orca-slicer --help` without `exec-home-read`                                           | exit 127: the wrapper execs `$HOME/.local/share/orca-slicer/AppRun`, i.e. inside the temp dir: `not found`                              |
| `orca-slicer --help` with `exec-home-read`                                              | exit 0, `OrcaSlicer-2.4.2: Usage: …`                                                                                                    |
| `orca-slicer --arrange 1 --slice 0 --outputdir out cube.stl` (no `DISPLAY`, home read)  | runs to the slicer's own validation (exit 205, `result.json` written, "Relative extruder addressing requires …"): **no display needed** |
| `xvfb-run -a true`                                                                      | never returns (killed at the 8 / 12 s timeout), no output                                                                               |
| `Xvfb :97 -nolisten tcp` alone                                                          | stays alive without output, creates neither `/tmp/.X97-lock` nor `/tmp/.X11-unix/X97`: it cannot come up without `/tmp`                 |
| `curl -sS -o /dev/null -w %{http_code} <loopback URL>` with `exec-network`              | `200`                                                                                                                                   |
| `write-path` (`create_dirs`) into a granted prefix that does not exist                  | `granted prefix '…/exp-missing' unavailable: No such file or directory`                                                                 |
| `mkdir -p` inside that missing prefix                                                   | `mkdir: Permission denied` (no Landlock rule for a missing root)                                                                        |
| `write-path` with `create_dirs` below an existing granted prefix; `list-path` recursive | ok (`sub/a.txt`, size 1)                                                                                                                |
| `rm -rf <prefix>/sub`                                                                   | ok                                                                                                                                      |

Also from the code (`src/plugin/api/plugin_exec.rs`): every program's process group is `SIGKILL`ed when the exec call returns, so 0.3.0's detached `nohup` installs and slice jobs die immediately; stdout / stderr are decoded lossily as UTF-8 and capped at 1 MiB; there is no stdin; `HOME`, `PATH`, `LD_*` cannot be set by the plugin. `read-path` returns at most 1 MiB with no offset.

## Outcome: `demonstrated`, with Two Parts `unsupported`

- **Demonstrated**: OrcaSlicer slices headless inside the profile when `HOME` is the real home (`exec-home-read`); `curl` reaches printers with `exec-network`; file work below an existing granted prefix works with `write-path` / `list-path` and plain programs (`rm`).
- **Unsupported**: `xvfb-run` / Xvfb (needs a writable `/tmp`); background programs that outlive their call.
- Branch taken in the port (`port-notes/print-farm.md`): slicing runs synchronously in a `schedule.fire` job (deadline 600 s), launched as `orca-slicer` directly (no `xvfb-run`, which is not requested; setting `orca_headless: always` reports why); the storage directory must exist before the plugin can use it (the page says so); installs of print-bridge and OrcaSlicer move to App Manager.

# Experiment: Print Farm's Programs Under the Narrowed Profile (B8)

Question: with print-farm 1.0.1's narrowed program profile (`exec-real-home` instead of `exec-home-read`, no `python3`, the manifest's `paths` only), does a slice still run, and are the home directory's credential stores closed to its programs?

Method: the runtime's `echo-fixture` component repacked by `experiments/b8-slice-exp.mjs` (copy of `.scratch/b8/slice-exp.mjs`; writes its outputs to `.scratch/b8/`) to request exactly print-farm's profile (capabilities `exec`, `exec-real-home`, `paths`; programs `orca-slicer`, `cat`; print-farm's 15 path prefixes), granted that and nothing else, installed with the smoke harness on `.tooling/bin/peckboard-a652ed82` together with print-farm's smoke fixture (scratch HOME with `~/.ssh/id_fixture`, `~/.aws/credentials`, `~/.local/share/orca-slicer/VERSION`; B7's fake `orca-slicer` first on PATH). Plugin schedules do not fire under `PECKBOARD_NO_RESUME` (core gap 2), so print-farm's own slice runner cannot be triggered on a scratch server; the echo component calls `exec#exec` and `paths#*` directly with the same inputs the runner uses. Box: Linux 7.0, Landlock ABI 8, seccomp available.

Run: `node design/plugin-runtime/experiments/b8-slice-exp.mjs && node scripts/plugin-smoke.mjs .tooling/bin/peckboard-a652ed82 .scratch/b8/echo-slice.wasm .scratch/b8/slice-exp.json` → `plugin smoke: ok` (16 steps).

## Results

| Probe                                                                                                                                                                                  | Result                                                                                                   |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| `write-path` of `printer.json`, `process.json`, `filament.json`, `model.stl`, `out/.keep` into `~/.local/share/peckboard-print-farm/jobs/exp`                                          | ok (audited `paths#write-path`)                                                                          |
| `orca-slicer --arrange 1 --slice 0 --load-settings <job>/printer.json;<job>/process.json --load-filaments <job>/filament.json --outputdir <job>/out <job>/model.stl` (`buildOrcaArgs`) | exit 0, `sandbox: landlock`, `sliced (fixture)`; audit `program 'orca-slicer', 11 arguments` (no values) |
| `read-path <job>/out/plate_1.gcode`                                                                                                                                                    | the fixture G-code (`total layers count = 50`)                                                           |
| `cat ~/.ssh/id_fixture` (same grant)                                                                                                                                                   | exit 1, `Permission denied`                                                                              |
| `cat ~/.local/share/orca-slicer/VERSION` (granted read)                                                                                                                                | exit 0, `2.4.2-fixture`                                                                                  |
| print-farm's own smoke, `orca-slicer --help` probe (`exec-real-home`, full request granted)                                                                                            | the probe reported `home=real`, `ssh=denied`, `aws=denied`, `orca=read`                                  |

The reply's `not_granted` named `exec-network` and `exec-user-env` (the echo component requests both; this grant left them out), as A10 specified.

## Outcome: `demonstrated` (Fixture Slicer); Real OrcaSlicer Not Available Here

- **Demonstrated**: a slice with print-farm's exact argv runs to completion in the narrowed profile; `HOME` is the real home; `~/.ssh` and `~/.aws` are unreadable; the granted OrcaSlicer directory is readable.
- **Not tested here**: the real OrcaSlicer CLI is not installed on this box. B7 ran the real 2.4.2 CLI only with `exec-home-read`. The coordinator must try, on a machine with OrcaSlicer installed by App Manager (port notes, "For the Coordinator").
- Branch taken: print-farm 1.0.1 requests `exec-real-home`, not `exec-home-read`.

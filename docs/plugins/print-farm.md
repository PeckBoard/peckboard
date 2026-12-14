---
title: Print Farm
parent: Plugins
nav_order: 23
---

# Print Farm

Print Farm runs a fleet of 3D printers from PeckBoard and slices models with the [OrcaSlicer](https://github.com/SoftFever/OrcaSlicer) CLI. A sidebar page shows every printer live — state, progress, layer, time left, temperatures, and a webcam snapshot — with pause, resume, and cancel; a Slice tab uploads STL / 3MF / STEP models, picks OrcaSlicer printer, filament, and process profiles, slices, previews the result in 3D (model view plus a layer-by-layer G-code view), and sends it to a printer. Agents get tools to do the same, except that a print never starts without a human saying so.

![The Print Farm page: printer cards with state, progress, temperatures, and webcam snapshots]({{ "/assets/screenshots/plugins/print-farm.png" | relative_url }})

Supported printers: **Klipper** (Moonraker), **OctoPrint**, **Prusa** (PrusaLink), and **Bambu Lab** in LAN mode through the [print-bridge](https://github.com/PeckBoard/print-bridge) helper. Bambu speaks MQTT and FTPS over TLS, which a WebAssembly plugin cannot reach, so print-bridge — a small native daemon on `127.0.0.1:7781`, not a registry plugin — translates them to plain HTTP. Newer Bambu firmware only allows third-party LAN control with **LAN-only mode and Developer Mode** enabled on the printer.

Print Farm does not install anything itself. When OrcaSlicer or print-bridge is missing, the setup banner says what is missing and links to [App Manager]({{ "/plugins/app-manager.html" | relative_url }}) (apps `orca-slicer` and `print-bridge`) with **Check again**, and tools tell the agent that you must install it. Its storage directory must exist too: create it once with `mkdir -p ~/.local/share/peckboard-print-farm`; until then the page and tools report that storage is unavailable. Print Farm may contact only the printers an admin lists: add each OctoPrint, Moonraker or PrusaLink printer's address (and a camera on another address) under **Printer addresses** in Settings → Plugins → Print Farm; Bambu Lab printers need no entry. With those in place and nothing else to fill in, Print Farm:

- runs OrcaSlicer as `orca-slicer` from PeckBoard's `PATH` — App Manager's wrapper in `~/.local/bin` works when that directory is on PeckBoard's `PATH`. The slicer runs headless; `xvfb-run` is not used.
- reads print-bridge's token from `~/.config/print-bridge/token`.
- picks the printer's own OrcaSlicer machine preset, and that preset's default process and filament.
- corrects a mistyped Bambu serial from the printer's certificate.

The plugin reads Orca's bundled vendor profiles and your own presets and resolves their `inherits` chains within the preset's own vendor. It slices a Bambu Studio project 3MF by keeping its geometry and applying the chosen profiles, and reports estimated time and filament from the sliced output.

The Bambu camera stays connected while the page is open and shows the latest frame. On weak printer Wi-Fi a frame can take a minute to arrive. The connection drops after a minute without viewers, because the printer allows only one camera client.
Click a printer to open its control panel. It shows every control that printer's connection supports and hides the rest:

- **Job**: pause, resume, stop, and print speed (Bambu speed levels, or a percentage on Klipper and OctoPrint).
- **Temperatures**: nozzle, bed, and chamber targets, with PLA / PETG / ABS presets.
- **Motion**: home, jog X/Y/Z, and motors off. Locked while printing.
- **Extruder**: extrude, retract, and filament load / unload. Extruding needs a nozzle at 170 °C or more.
- **Fans, light, AMS**: fan sliders, the chamber light, and AMS trays with the active one marked.
- **Files on the printer**: list, print, and delete.
- **Console**: send a single G-code line.
- **Camera**: the live view, and **Capture still**, which saves a picture to a gallery you can download from.
- **Health**: firmware, Wi-Fi signal, and printer errors (Bambu HMS codes, with a link to Bambu's wiki).

When you send a sliced file to a Bambu printer with an AMS, Print Farm reads which filaments the file uses and picks the AMS tray of the same type, closest colour first. It uses the external spool when that matches instead. The send panel has a spool picker per filament to change it, and warns when no loaded spool matches.

Bambu printers refuse every remote command — start, pause, temperatures, the light — unless **LAN Only Mode** and then **Developer Mode** are turned on in the printer's settings. Status, the camera, and uploads work without them. When the printer refuses, Print Farm says so and names the setting. With LAN Only Mode on, Bambu Handy and cloud printing stop working.

| Tool                      | What it does                                                                                     |
| ------------------------- | ------------------------------------------------------------------------------------------------ |
| `printer_list`            | Lists configured printers with credentials redacted                                              |
| `printer_status`          | Live status of one printer or all: state, progress, layer, times, temperatures                   |
| `printer_detail`          | Full status: speed, fans, light, Wi-Fi, firmware, AMS trays, errors                              |
| `printer_capabilities`    | Which controls a printer supports                                                                |
| `printer_errors`          | The printer's current errors with descriptions                                                   |
| `printer_set_temperature` | Sets a nozzle or bed target temperature                                                          |
| `printer_set_fan`         | Sets a fan speed                                                                                 |
| `printer_set_light`       | Turns the chamber light on or off                                                                |
| `printer_set_speed`       | Sets the print speed level or percentage                                                         |
| `printer_move`            | Homes, jogs an axis, or turns the motors off — asks you first                                    |
| `printer_extrude`         | Extrudes, retracts, loads, or unloads filament — asks you first                                  |
| `printer_gcode`           | Sends one G-code line — asks you first                                                           |
| `printer_files`           | Lists the files stored on a printer                                                              |
| `printer_file_delete`     | Deletes a file from a printer — asks you first                                                   |
| `profile_list`            | OrcaSlicer printer / filament / process profiles, filterable by vendor and name                  |
| `slice_model`             | Slices a project file or uploaded file id into G-code (or `.gcode.3mf` for Bambu); returns a job |
| `slice_status`            | Polls a slice job: log, output file, estimated time and filament                                 |
| `file_list`               | Lists models and sliced files in Print Farm's storage                                            |
| `file_delete`             | Deletes a stored file — asks you first                                                           |
| `print_upload`            | Uploads a sliced file to a printer without starting it                                           |
| `print_start`             | Queues a print, naming the spools it will use, and starts only on your "Start print"             |
| `print_list`              | Lists queued, running, and finished prints                                                       |
| `print_control`           | Pauses or cancels a print (resume is page-only — it moves hardware)                              |
| `print_snapshot`          | Grabs a live webcam frame, saves it, and shows the agent the picture                             |
| `camera_capture`          | Captures a still into the gallery and shows the agent the picture                                |
| `capture_list`            | Lists kept captures, newest first, optionally for one printer                                    |
| `capture_view`            | Shows the agent a kept capture (yours from the page too), an image file, or a printer's newest   |
| `profile_get`             | One preset: its own values, the resolved values after `inherits`, and its file                   |
| `profile_save`            | Creates or updates a User preset (inherits a system preset plus overrides)                       |
| `profile_delete`          | Deletes a User preset                                                                            |
| `farm_settings_get`       | The farm-wide slicing and monitoring defaults                                                    |
| `farm_settings_set`       | Changes farm-wide defaults                                                                       |
| `printer_settings_set`    | Sets a printer's installed plate, nozzle, and default presets                                    |

Camera tools return the image itself, so a vision-capable model can look at the print (spaghetti, warping, an empty bed) rather than a base64 string.

## Plate Type, Defaults, and Profiles

Every slice tells OrcaSlicer which **build plate** is installed (`curr_bed_type`), so the filament preset's bed temperature for that plate applies — without it Orca assumes Cool Plate, which gives PLA a 35 °C bed. The plate and every other slicing default resolve in this order: the slice itself, then the printer's settings, then the farm settings, then the preset.

- **Settings tab** (farm-wide): plate type (default Textured PEI), default material and quality, brim (off / auto / fixed width), auto-arrange and auto-orient, an optional bed temperature override for every filament, confirm-before-start, and monitoring — camera snapshot interval, Bambu HMS codes to ignore, and auto-pause on a failure.
- **Profiles tab**: browse printer, filament, and process presets by vendor, including your **User** presets. Duplicate a system preset into a User preset and edit it with typed fields — nozzle temperatures, bed temperature **per plate** (first and other layers), cooling, flow, max volumetric speed, layer height, walls, infill, brim, supports, speeds — or as raw JSON. User presets are written to OrcaSlicer's own user folder (`~/.config/OrcaSlicer/user/default/`), so the OrcaSlicer app sees them too; `~/.config/OrcaSlicer` must already exist, so run OrcaSlicer once first.

Slices run in the background, one at a time: `slice_model` and the Slice tab queue a job, and a schedule picks up the oldest queued job every 5 seconds. One slice may run for up to 560 seconds. A slice job still running when you upgrade from Print Farm 0.x is failed with "interrupted by the Print Farm 1.0 upgrade".
`slice_model` takes `bed_type`, `brim_width`, `bed_temp`, and an `overrides` map, and `slice_status` reports the **effective** plate and the bed and nozzle temperatures read back from the produced G-code. The slice panel shows the same and warns when the bed is below 45 °C on a PEI, engineering, or high-temperature plate.

PrusaLink has no API for heater control, so temperature changes on Prusa printers are reported as unsupported. A print start that times out keeps its confirmation, so retrying with the same token works and never starts the print twice.

If the agent cannot ask you (no live chat), the print waits on the page with a **Start print** button.

<details markdown="1">
<summary>Hooks, capabilities, settings, and storage</summary>

Hooks: `mcp.tool.invoke`, `http.request.before`, `http.request.authed`, and `schedule.fire` for the `slice-jobs` schedule.

At install it asks for:

- its own store and settings, and the `bridge_token` secret.
- outbound HTTP only to the print-bridge (the `bridge_url` setting, plus `127.0.0.1:7781`, the default bridge address, which is used while `bridge_url` is unset) and to the addresses listed in its **Printer addresses** setting (`printer_addresses`), LAN and loopback included. List there, as `scheme://host[:port]`, every OctoPrint, Moonraker or PrusaLink printer you add and any camera on another address; Bambu Lab printers go through print-bridge and need no entry. Like every address setting, only an admin can change it, in Settings → Plugins → Print Farm. A printer whose address is not listed shows offline with the refusal and "Add http://… in Settings → Plugins → Print Farm → Printer addresses", and the refusal is in the plugin's audit log. Print Farm 1.0.0 could reach any host; after the update to 1.0.1, list your existing printers' addresses once.
- to run these programs by name, and no others: `curl`, `orca-slicer`, `unzip`, `grep`, `head`, `tail`, `dd`, `rm`, `cp`, `mv`, and `sleep`. There is no shell and no `python3`: Bambu Studio project 3MFs are stripped to their geometry with `unzip` and `dd` (without `unzip` the original file is sliced).
- network access for those programs, for `curl` to reach printers (binary uploads, multipart forms, self-signed printer TLS). Print Farm runs `curl` only against the addresses above ("… is not one of Print Farm's printer addresses … (curl was not run)" otherwise), but that check follows the **Printer addresses** setting, not your grant: unticking the list on the consent screen while the setting stays filled stops brokered HTTP to those printers, not `curl`. While network access is granted, every one of its programs can reach any host, whatever the HTTP grant says.
- to show its programs your real home folder (`exec-real-home`): App Manager's `orca-slicer` wrapper looks under `$HOME`. Programs still read only the paths below, so `~/.ssh`, `~/.aws` and the rest of your home folder stay unreadable.
- read and write access to its storage directory and `~/.config/OrcaSlicer` (User presets), and read access to `~/.config/print-bridge` (the token file) and OrcaSlicer's install and profile directories.
- to ask you questions (the "Start print" confirmation), and to act as the signed-in user on its page.

A printer's API key, password or bearer token reaches `curl` in a file that exists only for that run (`curl -K`), never on its command line, so other processes cannot read it there; the audit log records only `program 'curl', N arguments, files: cfg`.

Settings: `bridge_url` (default `http://127.0.0.1:7781`), `printer_addresses` (the printer and camera addresses described above), `bridge_token` (a secret; empty or not granted uses `~/.config/print-bridge/token`), `orca_path` (the OrcaSlicer program name on PeckBoard's `PATH`, default `orca-slicer`; an absolute path or another name is refused), `orca_profiles_dir` (auto-detected; a directory outside the granted paths is skipped), `orca_headless` (kept for compatibility: `auto` and `never` work, `always` makes a slice fail because `xvfb-run` cannot start in the sandbox), and `storage_dir` (default `~/.local/share/peckboard-print-farm`; another directory must lie inside a granted path). Models, G-code, and snapshots are stored on disk there; printer records and job metadata live in the plugin data store.

</details>

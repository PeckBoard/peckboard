// B8 experiment: does a slice run with print-farm's narrowed exec profile
// (exec-real-home, no exec-home-read, the manifest's paths) using the fixture
// slicer from B7's smoke? The echo fixture is repacked to request exactly
// print-farm's program profile and calls exec / paths directly (schedules do
// not fire under PECKBOARD_NO_RESUME, so print-farm's own runner cannot be
// triggered on a scratch server).
// node .scratch/b8/slice-exp.mjs && node scripts/plugin-smoke.mjs .tooling/bin/peckboard-a652ed82 .scratch/b8/echo-slice.wasm .scratch/b8/slice-exp.json
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const WT = "/home/infra/peckboard/.wt-plugin-runtime";
const OUT = path.join(WT, ".scratch", "b8");
const PECK = path.join(WT, "target-plugins", "debug", "peck-plugin");
const pf = JSON.parse(
  fs.readFileSync(
    path.join(WT, "peck-plugins/print-farm/manifest.json"),
    "utf8",
  ),
);

const echo = JSON.parse(
  fs.readFileSync(
    path.join(WT, "peckboard-plugin-runtime/fixtures/echo/manifest.json"),
    "utf8",
  ),
);
echo.capabilities = echo.capabilities
  .filter((c) => c !== "exec-home-read")
  .concat(["exec-real-home"]);
echo.exec = { ...(echo.exec ?? {}), programs: ["orca-slicer", "cat"] };
echo.paths = pf.paths;
fs.writeFileSync(
  path.join(OUT, "echo-slice.json"),
  JSON.stringify(echo, null, 2),
);
execFileSync(
  PECK,
  [
    "pack",
    path.join(WT, "peckboard-plugin-runtime/fixtures/echo.wasm"),
    path.join(OUT, "echo-slice.json"),
    "-o",
    path.join(OUT, "echo-slice.wasm"),
  ],
  { stdio: "inherit" },
);

const JOB = "${PF_HOME}/.local/share/peckboard-print-farm/jobs/exp";
const call = (name, iface, func, input, expect) => ({
  name,
  mcp: {
    tool: "echo",
    arguments: { op: "call", iface, func, input: JSON.stringify(input) },
  },
  expect: expect ?? { never: 1 },
});
const write = (rel, content) =>
  call(
    `write-path ${rel}`,
    "paths",
    "write-path",
    { path: `${JOB}/${rel}`, content, create_dirs: true },
    { json: { path: { $regex: "jobs/exp/" } } },
  );

const scenario = {
  plugin: "echo-fixture",
  component: ".scratch/b8/echo-slice.wasm",
  fixture: "scripts/plugin-smoke/fixtures/print-farm.mjs",
  grant: {
    capabilities: ["exec", "exec-real-home", "paths"],
    exec_programs: ["orca-slicer", "cat"],
    paths: pf.paths,
  },
  steps: [
    write(
      "printer.json",
      JSON.stringify({
        type: "machine",
        name: "Acme One 0.4 nozzle",
        nozzle_diameter: ["0.4"],
      }),
    ),
    write(
      "process.json",
      JSON.stringify({ type: "process", layer_height: "0.2" }),
    ),
    write(
      "filament.json",
      JSON.stringify({ type: "filament", nozzle_temperature: ["210"] }),
    ),
    write("model.stl", "solid cube\nendsolid cube\n"),
    write("out/.keep", ""),
    call(
      "orca-slicer slices with print-farm's argv under the narrowed profile",
      "exec",
      "exec",
      {
        command: "orca-slicer",
        args: [
          "--arrange",
          "1",
          "--slice",
          "0",
          "--load-settings",
          `${JOB}/printer.json;${JOB}/process.json`,
          "--load-filaments",
          `${JOB}/filament.json`,
          "--outputdir",
          `${JOB}/out`,
          `${JOB}/model.stl`,
        ],
        timeout_secs: 10,
      },
      {
        json: {
          exit_code: 0,
          sandbox: "landlock",
          stdout: { $regex: "sliced" },
        },
      },
    ),
    call(
      "the G-code is in the storage dir",
      "paths",
      "read-path",
      { path: `${JOB}/out/plate_1.gcode` },
      { json: { content: { $regex: "total layers count = 50" } } },
    ),
    call(
      "same grant: ~/.ssh is unreadable",
      "exec",
      "exec",
      { command: "cat", args: ["${PF_HOME}/.ssh/id_fixture"], timeout_secs: 5 },
      {
        json: {
          exit_code: 1,
          sandbox: "landlock",
          stderr: { $regex: "Permission denied" },
        },
      },
    ),
    call(
      "same grant: the granted orca-slicer dir is readable",
      "exec",
      "exec",
      {
        command: "cat",
        args: ["${PF_HOME}/.local/share/orca-slicer/VERSION"],
        timeout_secs: 5,
      },
      { json: { exit_code: 0, stdout: { $regex: "2.4.2-fixture" } } },
    ),
  ],
};
fs.writeFileSync(
  path.join(OUT, "slice-exp.json"),
  JSON.stringify(scenario, null, 2),
);
console.log("wrote", path.join(OUT, "slice-exp.json"));

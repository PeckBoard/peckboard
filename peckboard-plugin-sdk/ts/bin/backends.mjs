// JavaScript engines `peck-plugin-build` can componentize with: jco
// arguments per backend. Both build the same world from the same generated
// entry, so a plugin that hits a limit of one engine can switch with
// `--backend <name>` or `"peckPlugin": {"backend": "<name>"}` in its
// `package.json`. Measurements and engine gaps:
// `design/plugin-runtime/experiments/ts-toolchain.md`.
import { fileURLToPath } from "node:url";

const config = (name) => fileURLToPath(new URL(name, import.meta.url));

export const BACKENDS = {
  // QuickJS through componentize-qjs, synchronous exports. `console`, `URL`
  // and `URLSearchParams` come from the SDK (`src/`); see the config. The
  // generated prelude (`PRELUDE_BACKENDS`) adds them to `globalThis`, with
  // `crypto` and a per-instance `Math.random`.
  quickjs: [
    "--backend",
    "quickjs",
    "--backend-qjs-disable-async",
    "--bundle-config",
    config("./rolldown.quickjs.config.mjs"),
  ],
  // SpiderMonkey through ComponentizeJS: fuller Web API (`structuredClone`,
  // `crypto`, `TextEncoder`, …), about 10 MB more per component. WASI HTTP
  // and the fetch event are off: they would import `wasi:http`, which the
  // runtime never links.
  starlingmonkey: [
    "--backend",
    "starlingmonkey",
    "--bundle-config",
    config("./rolldown.config.mjs"),
    "--disable",
    "http",
    "fetch-event",
  ],
};

// A2c: the qualifying backend with the smaller component.
export const DEFAULT_BACKEND = "quickjs";

// Backends whose generated entry imports the SDK prelude (`src/globals.js`).
// QuickJS snapshots its engine state at build time, so `Math.random` would
// replay one sequence in every instance, and it has no `crypto`, no global
// `console` and no `URL`. StarlingMonkey has all of them and reseeds per
// instance (A2d: verified by `tests/sdk_fixtures.rs`).
export const PRELUDE_BACKENDS = new Set(["quickjs"]);

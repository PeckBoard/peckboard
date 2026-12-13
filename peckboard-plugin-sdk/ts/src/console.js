// `console` for engines without one (QuickJS): `peck-plugin-build` injects
// this module for the free identifier `console` when it builds with the
// QuickJS backend, so plugin code that logs keeps working and its output
// goes to the Peckboard log through the always-allowed `log` import
// (otherwise jco would import `jco:node/console`, which Peckboard never
// links). StarlingMonkey has its own `console`.
import { log } from "./index.js";

function text(v) {
  if (typeof v === "string") return v;
  if (v instanceof Error) return v.stack || `${v.name}: ${v.message}`;
  try {
    const s = JSON.stringify(v);
    return s === undefined ? String(v) : s;
  } catch {
    return String(v);
  }
}

function at(level) {
  return (...args) => log(level, args.map(text).join(" "));
}

const counts = new Map();
const timers = new Map();

const console = {
  log: at("info"),
  info: at("info"),
  debug: at("debug"),
  trace: at("debug"),
  warn: at("warn"),
  error: at("error"),
  dir: at("info"),
  assert(cond, ...args) {
    if (!cond) log("error", ["Assertion failed", ...args].map(text).join(" "));
  },
  count(label = "default") {
    const n = (counts.get(label) ?? 0) + 1;
    counts.set(label, n);
    log("info", `${label}: ${n}`);
  },
  countReset(label = "default") {
    counts.delete(label);
  },
  time(label = "default") {
    timers.set(label, Date.now());
  },
  timeLog(label = "default", ...args) {
    const t = timers.get(label);
    if (t !== undefined)
      log(
        "info",
        [`${label}: ${Date.now() - t}ms`, ...args].map(text).join(" "),
      );
  },
  timeEnd(label = "default") {
    console.timeLog(label);
    timers.delete(label);
  },
  group() {},
  groupCollapsed() {},
  groupEnd() {},
  table: at("info"),
};

export default console;

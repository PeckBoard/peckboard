// Peckboard plugin SDK for TypeScript / JavaScript guests.
//
// Plugin code calls host functions with `hostCall(name, input)` (the same
// call shape as 0.x plugins: `hostCall("peckboard_store_put", {...})`)
// or the typed helpers below. The build script (`peck-plugin-build`)
// generates the component's entry module, which imports exactly the
// contract functions the plugin's code names as string literals (or its
// `package.json` lists under `peckPlugin.imports`), each allowed by the
// manifest, and registers them here before any export runs.

const TABLE = Symbol.for("peckboard.plugin.host-table");

/** A host call failed: a capability denial (`denied: …`), a failed operation,
 * or an `{"error": …}` reply. */
export class HostError extends Error {
  constructor(name, message) {
    super(message);
    this.name = "HostError";
    this.hostFunction = name;
  }
}

/** Called by the generated entry module. Not for plugin code. */
export function __registerHostFunctions(table) {
  globalThis[TABLE] = table;
}

/** Install host functions for unit tests running outside a component
 * (for example under vitest). `table` maps names (`store_put`, with or
 * without the `peckboard_` prefix) to `(input: string) => string`
 * functions that throw on error. */
export function setHostFunctionsForTesting(table) {
  const out = {};
  for (const [k, v] of Object.entries(table)) out[normalize(k)] = v;
  globalThis[TABLE] = out;
}

function normalize(name) {
  return name.startsWith("peckboard_") ? name.slice("peckboard_".length) : name;
}

function errorText(e) {
  if (typeof e === "string") return e;
  if (e && typeof e.payload === "string") return e.payload;
  if (e && e.payload !== undefined) return JSON.stringify(e.payload);
  if (e && typeof e.message === "string") return e.message;
  return String(e);
}

/** Call a host function with a string input; returns the raw reply. */
export function hostCallRaw(name, input) {
  const key = normalize(name);
  const table = globalThis[TABLE];
  const f = table && table[key];
  if (typeof f !== "function") {
    throw new HostError(
      key,
      table
        ? `host function '${key}' is not imported by this component: the manifest does not request its capability (or marks it hooks_only), or the plugin's code does not name it; write the name as a string literal (hostCall("${key}", …)) or list it under "peckPlugin": {"imports": ["${key}"]} in package.json, then rebuild`
        : `host function '${key}' called outside a plugin component (use setHostFunctionsForTesting in tests)`,
    );
  }
  try {
    return f(input);
  } catch (e) {
    throw new HostError(key, errorText(e));
  }
}

/** Call a host function with a JSON-serializable input and return its parsed
 * JSON reply. Throws `HostError` on any failure, including an
 * `{"error": …}` reply. */
export function hostCall(name, input) {
  const out = hostCallRaw(name, JSON.stringify(input ?? {}));
  if (out === "") return null;
  let parsed;
  try {
    parsed = JSON.parse(out);
  } catch (e) {
    throw new HostError(
      normalize(name),
      `host returned invalid JSON: ${errorText(e)}`,
    );
  }
  if (
    parsed &&
    typeof parsed === "object" &&
    parsed.error !== undefined &&
    parsed.error !== null
  ) {
    throw new HostError(
      normalize(name),
      typeof parsed.error === "string"
        ? parsed.error
        : JSON.stringify(parsed.error),
    );
  }
  return parsed;
}

/** Write to the Peckboard log. Never throws. */
export function log(level, message) {
  try {
    hostCallRaw("log", JSON.stringify({ level, message: String(message) }));
  } catch {
    // Logging never fails the caller.
  }
}

/** Read one of this plugin's settings; `null` when unset. */
export function getSetting(key) {
  const r = hostCall("get_plugin_setting", { key });
  return r?.value ?? null;
}

/** Brokered HTTP: `{url, method?, headers?, body?, timeout_secs?}` →
 * `{status, headers, body, truncated, final_url}`. */
export function httpRequest(input) {
  return hostCall("http_request", input);
}

/** Who the current call acts for. */
export function callerScope() {
  return hostCall("caller_scope", {});
}
/** This plugin's own effective network grant: `{http, hosts, origins,
 * loopback, lan, exec_network, network_programs, all_programs_network}`.
 * `origins` are the granted origin settings' current values and the
 * entries of the granted origin list settings, as `scheme://host:port`.
 * Needs no capability. Use it to bind a program with network access (for
 * example `curl`) to the granted targets. */
export function networkGrant() {
  return hostCall("granted_network", {});
}

/** Hook verdicts (`{"verdict": "allow" | "cancel" | "skip", …}`). */
export const Verdict = Object.freeze({
  allow(payload) {
    return payload === undefined
      ? { verdict: "allow" }
      : { verdict: "allow", payload };
  },
  cancel(reason, data) {
    return data === undefined
      ? { verdict: "cancel", reason }
      : { verdict: "cancel", reason, data };
  },
  skip() {
    return { verdict: "skip" };
  },
});

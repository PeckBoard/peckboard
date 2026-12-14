/** A host call failed: a capability denial (`denied: …`), a failed
 * operation, or an `{"error": …}` reply. */
export declare class HostError extends Error {
  readonly hostFunction: string;
  constructor(name: string, message: string);
}

/** A host function as registered by the generated entry module. */
export type RawHostFunction = (input: string) => string;

/** Called by the generated entry module. Not for plugin code. */
export declare function __registerHostFunctions(
  table: Record<string, RawHostFunction>,
): void;

/** Install host functions for unit tests running outside a component.
 * Keys are host-function names with or without the `peckboard_` prefix. */
export declare function setHostFunctionsForTesting(
  table: Record<string, RawHostFunction>,
): void;

/** Call a host function with a string input; returns the raw reply. */
export declare function hostCallRaw(name: string, input: string): string;

/** Call a host function (`"store_put"` or `"peckboard_store_put"`) with a
 * JSON input; returns the parsed reply. Throws `HostError`. */
export declare function hostCall(name: string, input?: unknown): any;

/** Write to the Peckboard log. Never throws. */
export declare function log(
  level: "debug" | "info" | "warn" | "error",
  message: unknown,
): void;

/** Read one of this plugin's settings; `null` when unset. */
export declare function getSetting(key: string): any;

/** Input of `httpRequest`. */
export interface HttpRequestInput {
  url: string;
  method?: string;
  headers?: Record<string, string>;
  body?: string;
  timeout_secs?: number;
}

/** Brokered HTTP. */
export declare function httpRequest(input: HttpRequestInput): any;

/** Who the current call acts for. */
export declare function callerScope(): any;

/** This plugin's own effective network grant (`networkGrant()`). */
export interface NetworkGrant {
  /** Capability `http` is granted. */
  http: boolean;
  /** Granted host patterns (`api.example.com`, `*.example.org:8443`). */
  hosts: string[];
  /** Current values of the granted origin settings and entries of the
   * granted origin list settings, as `scheme://host:port`. */
  origins: string[];
  loopback: boolean;
  lan: boolean;
  /** Capability `exec-network` is granted. */
  exec_network: boolean;
  /** Granted `exec` programs that may open network connections. */
  network_programs: string[];
  /** Every program may (the manifest names no `exec.network_programs`). */
  all_programs_network: boolean;
}

/** This plugin's own effective network grant. Needs no capability. */
export declare function networkGrant(): NetworkGrant;

/** A hook verdict as Peckboard reads it. */
export type VerdictValue =
  | { verdict: "allow"; payload?: unknown }
  | { verdict: "cancel"; reason: string; data?: unknown }
  | { verdict: "skip" };

export declare const Verdict: {
  allow(payload?: unknown): VerdictValue;
  cancel(reason: string, data?: unknown): VerdictValue;
  skip(): VerdictValue;
};

/** What a plugin's entry module exports. `handle` returns a string (passed
 * through) or any other value (serialized as JSON); throwing fails the
 * call with the error's message. */
export interface PluginModule {
  setup?(): void;
  handle(hook: string, payload: string): unknown;
  shutdown?(): void;
}

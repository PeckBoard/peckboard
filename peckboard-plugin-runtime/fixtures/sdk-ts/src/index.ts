// Test guest built with the TypeScript plugin SDK (StarlingMonkey through
// `peck-plugin-build`). Hook `mcp.tool.invoke`; the payload's `op` selects
// the behaviour:
//
// - `echo`: return the payload.
// - `store` `{key, value}`: `store_put` then `store_get`; returns the reply.
// - `http` `{url}`: `http_request`; returns the reply (a denial throws).
// - `spin` `{ms}`: busy-loop for `ms` milliseconds.
// - `loop`: never return.
// - `alloc` `{bytes}`: allocate and touch `bytes` bytes.
// - `counter`: per-instance call counter.
// - `inits`: how many times `init` ran in this instance.
// - `verdict` `{cancel?}`: a cancel verdict with that reason, else skip.
import { Verdict, hostCall, httpRequest, log } from "peckboard-plugin-sdk";

let inits = 0;
let counter = 0;
const kept: Uint8Array[] = [];

export function init(): void {
  inits += 1;
  log("info", "sdk-ts fixture initialised");
}

export function handle(hook: string, payload: string): unknown {
  const v = JSON.parse(payload);
  switch (v.op ?? "echo") {
    case "echo":
      return { hook, payload: v };
    case "store":
      hostCall("peckboard_store_put", { key: v.key, value: v.value });
      return hostCall("store_get", { key: v.key });
    case "http":
      return httpRequest({ url: v.url });
    case "spin": {
      const end = Date.now() + (v.ms ?? 0);
      let x = 0;
      while (Date.now() < end) x += 1;
      return `spun ${x > 0}`;
    }
    case "loop": {
      let x = 0;
      for (;;) x = (x + 1) | 0;
    }
    case "alloc": {
      const buf = new Uint8Array(v.bytes ?? 0);
      buf.fill(1);
      kept.push(buf);
      const n = buf.length;
      kept.length = 0;
      return String(n);
    }
    case "counter":
      counter += 1;
      return String(counter);
    case "inits":
      return String(inits);
    case "verdict":
      return v.cancel ? Verdict.cancel(v.cancel) : Verdict.skip();
    default:
      throw new Error(`unknown op '${v.op}'`);
  }
}

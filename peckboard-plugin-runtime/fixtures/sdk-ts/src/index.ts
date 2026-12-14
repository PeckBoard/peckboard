// Test guest built with the TypeScript plugin SDK (`peck-plugin-build`,
// either backend). Hook `mcp.tool.invoke`; the payload's `op` selects the
// behaviour:
//
// - `echo`: return the payload.
// - `store` `{key, value}`: `store_put` then `store_get`; returns the reply.
// - `http` `{url}`: `http_request`; returns the reply (a denial throws).
// - `spin` `{ms}`: busy-loop for `ms` milliseconds.
// - `loop`: never return.
// - `alloc` `{bytes}`: allocate and touch `bytes` bytes.
// - `counter`: per-instance call counter.
// - `setups`: how many times `setup` ran in this instance.
// - `verdict` `{cancel?}`: a cancel verdict with that reason, else skip.
// - `random`: `Math.random()`, `crypto.randomUUID()` and 16 bytes of
//   `crypto.getRandomValues` (hex).
// - `globals`: uses `console`, `URL` and `URLSearchParams` through
//   `globalThis` (as library code does) and reports what it saw.
//
// The component imports only the host functions this code names
// (`store_put`, `store_get`, `http_request` through `httpRequest`, `log`)
// plus `caller_scope`, listed under `peckPlugin.imports` in `package.json`
// to exercise that escape hatch (`tests/sdk_fixtures.rs` checks the set).
import { Verdict, hostCall, httpRequest, log } from "peckboard-plugin-sdk";

const g: any = globalThis;

function hex(b: Uint8Array): string {
  return Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
}

let setups = 0;
let counter = 0;
const kept: Uint8Array[] = [];

export function setup(): void {
  setups += 1;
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
    case "setups":
      return String(setups);
    case "verdict":
      return v.cancel ? Verdict.cancel(v.cancel) : Verdict.skip();
    case "random":
      return {
        math: [Math.random(), Math.random()],
        uuid: g.crypto.randomUUID(),
        bytes: hex(g.crypto.getRandomValues(new Uint8Array(16))),
      };
    case "globals": {
      g.console.log("sdk-ts fixture globals", { ok: true });
      const u = new g.URL("https://Example.com/a/../b?c=1#d");
      const q = new g.URLSearchParams({ a: "x y", b: "ü" });
      return {
        console: typeof g.console.log,
        sameConsole: g.console === console,
        url: u.href,
        param: u.searchParams.get("c"),
        query: q.toString(),
        crypto: typeof g.crypto?.getRandomValues,
      };
    }
    default:
      throw new Error(`unknown op '${v.op}'`);
  }
}

import assert from "node:assert/strict";
import { test } from "node:test";

import { entrySource } from "../bin/entry.mjs";
import {
  HostError,
  Verdict,
  callerScope,
  getSetting,
  hostCall,
  hostCallRaw,
  log,
  setHostFunctionsForTesting,
} from "../src/index.js";

test("hostCall serializes input, parses the reply and accepts the peckboard_ prefix", () => {
  const seen = [];
  setHostFunctionsForTesting({
    peckboard_store_put: (input) => {
      seen.push(JSON.parse(input));
      return '{"ok":true}';
    },
    get_plugin_setting: () => '{"value":"x"}',
    caller_scope: () => '{"folder":"/f"}',
  });
  assert.deepEqual(hostCall("peckboard_store_put", { key: "k" }), { ok: true });
  assert.deepEqual(hostCall("store_put", { key: "j" }), { ok: true });
  assert.deepEqual(seen, [{ key: "k" }, { key: "j" }]);
  assert.equal(getSetting("a"), "x");
  assert.deepEqual(callerScope(), { folder: "/f" });
});

test("errors become HostError: thrown payloads, error replies, missing functions", () => {
  setHostFunctionsForTesting({
    http_request: () => {
      const e = new Error("component error");
      e.payload = "denied: host 'evil.com:443' is not in the network grant";
      throw e;
    },
    store_get: () => '{"error":"no such key"}',
    store_list: () => "not json",
  });
  assert.throws(
    () => hostCall("http_request", { url: "https://evil.com/" }),
    (e) =>
      e instanceof HostError &&
      e.message.startsWith("denied: ") &&
      e.hostFunction === "http_request",
  );
  assert.throws(() => hostCall("store_get", {}), /no such key/);
  assert.throws(() => hostCall("store_list", {}), /invalid JSON/);
  assert.throws(
    () => hostCallRaw("list_cards", "{}"),
    /does not request its capability/,
  );
});

test("log never throws", () => {
  setHostFunctionsForTesting({});
  log("info", "hello");
});

test("verdict shapes", () => {
  assert.deepEqual(Verdict.skip(), { verdict: "skip" });
  assert.deepEqual(Verdict.allow(), { verdict: "allow" });
  assert.deepEqual(Verdict.allow({ a: 1 }), {
    verdict: "allow",
    payload: { a: 1 },
  });
  assert.equal(
    JSON.stringify(Verdict.cancel("no")),
    '{"verdict":"cancel","reason":"no"}',
  );
  assert.deepEqual(Verdict.cancel("no", 2), {
    verdict: "cancel",
    reason: "no",
    data: 2,
  });
});

test("generated entry imports exactly the given functions", () => {
  const src = entrySource(
    [
      {
        module: "peckboard:plugin/store@1.0.0",
        js: "storePut",
        legacy: "store_put",
      },
      {
        module: "peckboard:plugin/store@1.0.0",
        js: "storeGet",
        legacy: "store_get",
      },
      { module: "peckboard:plugin/log@1.0.0", js: "log", legacy: "log" },
    ],
    "../src/index.ts",
  );
  assert.match(src, /import \* as i0 from "peckboard:plugin\/store@1\.0\.0";/);
  assert.match(src, /import \* as i1 from "peckboard:plugin\/log@1\.0\.0";/);
  assert.match(
    src,
    /"store_get": \(input: string\): string => i0\.storeGet\(input\),/,
  );
  assert.match(src, /import \* as plugin from "\.\.\/src\/index\.ts";/);
  assert.doesNotMatch(src, /http/);
  for (const name of ["init", "handle", "shutdown"])
    assert.match(src, new RegExp(`export function ${name}\\(`));
});

test("generated entry refuses a Promise from handle or init", () => {
  const src = entrySource([], "./plugin");
  assert.match(src, /function notAsync\(/);
  assert.match(src, /notAsync\("init", r\);/);
  assert.match(src, /notAsync\("handle", r\);/);
  // Run the generated checks without a TypeScript compiler: strip the
  // imports and the few type annotations, then evaluate.
  const js = src
    .replace(/^import .*$/gm, "")
    .replace(/^export /gm, "")
    .replace(/\((\w+): any\)/g, "($1)")
    .replace(/\(r as any\)/g, "r")
    .replace(/: (string|unknown|void|any)\b/g, "");
  const run = new Function("plugin", `${js}\nreturn { init, handle };`);
  const sync = run({ handle: () => ({ ok: 1 }) });
  assert.equal(sync.handle("h", "{}"), '{"ok":1}');
  const asyncPlugin = run({
    init: async () => {},
    handle: async () => ({ ok: 1 }),
  });
  assert.throws(
    () => asyncPlugin.handle("h", "{}"),
    /handle returned a Promise/,
  );
  assert.throws(() => asyncPlugin.init(), /init returned a Promise/);
});

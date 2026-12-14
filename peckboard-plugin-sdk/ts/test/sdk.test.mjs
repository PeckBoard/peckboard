import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import {
  BACKENDS,
  DEFAULT_BACKEND,
  PRELUDE_BACKENDS,
} from "../bin/backends.mjs";
import { entrySource, preludeSource } from "../bin/entry.mjs";
import { installQuickjsGlobals, uuidV4, xoshiro128 } from "../src/globals.js";
import {
  analyzeBundle,
  globalsUsed,
  namesInAst,
  stringLiterals,
} from "../bin/globals-use.mjs";
import {
  PRELUDE_FUNCTIONS,
  findFunction,
  referencedFunctions,
  resolveHostFunctions,
} from "../bin/host-functions.mjs";
import {
  HostError,
  Verdict,
  callerScope,
  getSetting,
  hostCall,
  hostCallRaw,
  networkGrant,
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

test("networkGrant calls granted_network with an empty input", () => {
  const seen = [];
  setHostFunctionsForTesting({
    granted_network: (input) => {
      seen.push(input);
      return '{"hosts":[],"origins":["http://10.0.0.5:80"],"exec_network":true}';
    },
  });
  assert.deepEqual(networkGrant().origins, ["http://10.0.0.5:80"]);
  assert.deepEqual(seen, ["{}"]);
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
  for (const name of ["setup", "handle", "shutdown"])
    assert.match(src, new RegExp(`export function ${name}\\(`));
});

test("generated entry refuses a Promise from handle or setup", () => {
  const src = entrySource([], "./plugin");
  assert.match(src, /function notAsync\(/);
  assert.match(src, /notAsync\("setup", r\);/);
  assert.match(src, /notAsync\("handle", r\);/);
  // Run the generated checks without a TypeScript compiler: strip the
  // imports and the few type annotations, then evaluate.
  const js = src
    .replace(/^import .*$/gm, "")
    .replace(/^export /gm, "")
    .replace(/\((\w+): any\)/g, "($1)")
    .replace(/\(r as any\)/g, "r")
    .replace(/: (string|unknown|void|any)\b/g, "");
  const run = new Function("plugin", `${js}\nreturn { setup, handle };`);
  const sync = run({ handle: () => ({ ok: 1 }) });
  assert.equal(sync.handle("h", "{}"), '{"ok":1}');
  const asyncPlugin = run({
    setup: async () => {},
    handle: async () => ({ ok: 1 }),
  });
  assert.throws(
    () => asyncPlugin.handle("h", "{}"),
    /handle returned a Promise/,
  );
  assert.throws(() => asyncPlugin.setup(), /setup returned a Promise/);
});

test("both JavaScript backends are selectable and the default is one of them", () => {
  assert.deepEqual(Object.keys(BACKENDS).sort(), ["quickjs", "starlingmonkey"]);
  assert.ok(Object.hasOwn(BACKENDS, DEFAULT_BACKEND));
  for (const [name, args] of Object.entries(BACKENDS)) {
    assert.deepEqual(args.slice(0, 2), ["--backend", name]);
  }
  // StarlingMonkey would otherwise import wasi:http, which is never linked.
  assert.deepEqual(BACKENDS.starlingmonkey.slice(-3), [
    "--disable",
    "http",
    "fetch-event",
  ]);
  for (const args of Object.values(BACKENDS)) {
    const i = args.indexOf("--bundle-config");
    assert.ok(i > 0 && existsSync(args[i + 1]), args[i + 1]);
  }
});

test("the QuickJS URL and URLSearchParams follow WHATWG", async () => {
  const { default: USP } = await import("../src/url-search-params.js");
  const { default: U } = await import("../src/url.js");
  const p = new USP({ state: "open", labels: "bug,help wanted" });
  p.set("per_page", "100");
  assert.equal(
    p.toString(),
    "state=open&labels=bug%2Chelp+wanted&per_page=100",
  );
  const u = new U("https://API.example.com:443/a/../b?x=1#f");
  assert.equal(u.href, "https://api.example.com/b?x=1#f");
  assert.equal(u.searchParams.get("x"), "1");
  assert.throws(() => new U("not a url"), TypeError);
});
test("the QuickJS console writes through the log import", async () => {
  const seen = [];
  setHostFunctionsForTesting({
    log: (input) => {
      seen.push(JSON.parse(input));
      return "{}";
    },
  });
  const { default: con } = await import("../src/console.js");
  con.log("a", 1, { b: [2] });
  con.warn("w");
  con.error(new Error("boom"));
  con.assert(true, "never");
  con.assert(false, "asserted");
  assert.deepEqual(seen.slice(0, 2), [
    { level: "info", message: 'a 1 {"b":[2]}' },
    { level: "warn", message: "w" },
  ]);
  assert.equal(seen[2].level, "error");
  assert.match(seen[2].message, /boom/);
  assert.deepEqual(seen[3], {
    level: "error",
    message: "Assertion failed asserted",
  });
  assert.equal(seen.length, 4);
  setHostFunctionsForTesting({});
});

test("peck-plugin-build refuses an unknown backend, from the flag or package.json", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "peck-build-"));
  try {
    mkdirSync(path.join(dir, "src"));
    writeFileSync(path.join(dir, "manifest.json"), '{"id":"x"}');
    writeFileSync(path.join(dir, "src/index.ts"), "");
    const build = fileURLToPath(new URL("../bin/build.mjs", import.meta.url));
    const flag = spawnSync(process.execPath, [build, "--backend", "nope"], {
      cwd: dir,
      encoding: "utf8",
    });
    assert.equal(flag.status, 2);
    assert.match(flag.stderr, /unknown backend 'nope'/);
    writeFileSync(
      path.join(dir, "package.json"),
      '{"peckPlugin":{"backend":"spidermonkey"}}',
    );
    const pkg = spawnSync(process.execPath, [build], {
      cwd: dir,
      encoding: "utf8",
    });
    assert.equal(pkg.status, 2);
    assert.match(pkg.stderr, /unknown backend 'spidermonkey'/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

/** A fake global object and a counting host random source. */
function fakeGlobals(shims = {}) {
  const calls = [];
  let next = 1;
  const target = { Math: { random: () => 0.5 } };
  const getRandomBytes = (n) => {
    calls.push(n);
    return Uint8Array.from({ length: n }, () => next++ & 0xff);
  };
  return {
    target,
    calls,
    g: installQuickjsGlobals(getRandomBytes, target, shims),
  };
}

test("QuickJS globals: console, URL and URLSearchParams on the global object", async () => {
  const { default: con } = await import("../src/console.js");
  const { default: U } = await import("../src/url.js");
  const { default: USP } = await import("../src/url-search-params.js");
  const { target } = fakeGlobals({ URL: U, URLSearchParams: USP });
  assert.equal(target.console, con);
  assert.equal(target.URL, U);
  assert.equal(target.URLSearchParams, USP);
  assert.equal(typeof target.crypto.getRandomValues, "function");
  assert.equal(typeof target.crypto.randomUUID, "function");
  assert.ok(!Object.keys(target).includes("crypto"), "not enumerable");
});

test("QuickJS globals: no host randomness before live(), so the snapshot holds none", () => {
  const { target, calls, g } = fakeGlobals();
  assert.throws(
    () => target.crypto.randomUUID(),
    /not available while plugin modules initialise/,
  );
  assert.throws(
    () => target.crypto.getRandomValues(new Uint8Array(4)),
    /not available while plugin modules initialise/,
  );
  assert.equal(target.Math.random(), 0.5, "engine generator until live");
  assert.deepEqual(calls, []);
  g.live();
  assert.deepEqual(calls, [16], "Math.random seeded from 16 host bytes");
  const r = target.Math.random();
  assert.ok(r >= 0 && r < 1 && r !== 0.5);
  g.live();
  assert.deepEqual(calls, [16], "live() seeds once");
});

test("QuickJS globals: getRandomValues and randomUUID read host bytes per call", () => {
  const { target, calls, g } = fakeGlobals();
  g.live();
  const a = new Uint16Array(3);
  assert.equal(target.crypto.getRandomValues(a), a);
  assert.deepEqual(calls.slice(1), [6]);
  assert.ok(a.some((x) => x !== 0));
  const u1 = target.crypto.randomUUID();
  const u2 = target.crypto.randomUUID();
  const v4 =
    /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
  assert.match(u1, v4);
  assert.match(u2, v4);
  assert.notEqual(u1, u2);
  assert.throws(
    () => target.crypto.getRandomValues(new Float64Array(1)),
    TypeError,
  );
  assert.throws(() => target.crypto.getRandomValues([1, 2]), TypeError);
  assert.throws(
    () => target.crypto.getRandomValues(new Uint8Array(65537)),
    (e) => e.name === "QuotaExceededError",
  );
  assert.equal(target.crypto.getRandomValues(new Uint8Array(0)).length, 0);
});

test("uuidV4 sets the version and variant bits", () => {
  assert.equal(
    uuidV4(new Uint8Array(16).fill(0xff)),
    "ffffffff-ffff-4fff-bfff-ffffffffffff",
  );
  assert.equal(
    uuidV4(new Uint8Array(16)),
    "00000000-0000-4000-8000-000000000000",
  );
});

test("xoshiro128 gives doubles in [0, 1) that depend on the seed", () => {
  const seed = (x) => new Uint8Array(16).fill(x);
  const a = xoshiro128(seed(1));
  const b = xoshiro128(seed(2));
  const xs = Array.from({ length: 1000 }, () => a());
  assert.ok(xs.every((x) => x >= 0 && x < 1));
  assert.ok(new Set(xs).size === xs.length);
  assert.notEqual(xoshiro128(seed(1))(), b());
  assert.equal(xoshiro128(seed(1))(), xs[0], "deterministic per seed");
  const zero = xoshiro128(seed(0));
  assert.notEqual(zero(), zero(), "all-zero seed is not a fixed point");
});

test("QuickJS prelude is imported first and goes live in setup", () => {
  assert.ok(PRELUDE_BACKENDS.has("quickjs"));
  assert.ok(!PRELUDE_BACKENDS.has("starlingmonkey"));
  const prelude = preludeSource(
    "wasi:random/random@0.2.12",
    "/sdk/src/globals.js",
  );
  assert.match(
    prelude,
    /import \* as random from "wasi:random\/random@0\.2\.12";/,
  );
  assert.match(prelude, /random\.getRandomBytes\(BigInt\(n\)\)/);
  const src = entrySource(
    [{ module: "peckboard:plugin/log@1.0.0", js: "log", legacy: "log" }],
    "../src/index.ts",
    { prelude: "./prelude.ts" },
  );
  const firstImport = src.split("\n").find((l) => l.startsWith("import "));
  assert.equal(
    firstImport,
    'import { globals as peckGlobals } from "./prelude.ts";',
  );
  assert.match(
    src,
    /try \{\n    peckGlobals\.live\(\);\n    if \(typeof p\.setup/,
  );
  assert.doesNotMatch(entrySource([], "./p"), /peckGlobals/);
});

test("QuickJS globals: URL and URLSearchParams only when the prelude passes them", () => {
  const { target } = fakeGlobals();
  assert.equal(typeof target.console, "object");
  assert.equal(typeof target.crypto, "object");
  assert.ok(!("URL" in target));
  assert.ok(!("URLSearchParams" in target));
});

test("QuickJS prelude imports the URL shims it is given, and only those", () => {
  const none = preludeSource(
    "wasi:random/random@0.2.12",
    "/sdk/src/globals.js",
  );
  assert.doesNotMatch(none, /url/i);
  assert.match(
    none,
    /installQuickjsGlobals\(\n[^]*globalThis,\n  \{  \},\n\);/,
  );
  const both = preludeSource(
    "wasi:random/random@0.2.12",
    "/sdk/src/globals.js",
    {
      URLSearchParams: "/sdk/src/url-search-params.js",
      URL: "/sdk/src/url.js",
    },
  );
  assert.match(both, /^import URL from "\/sdk\/src\/url\.js";$/m);
  assert.match(
    both,
    /^import URLSearchParams from "\/sdk\/src\/url-search-params\.js";$/m,
  );
  assert.match(both, /\{ URL, URLSearchParams \}/);
  assert.throws(
    () => preludeSource("r", "g", { "a-b": "x" }),
    /not an identifier/,
  );
});

test("names in the syntax tree: identifiers and properties count, strings do not", () => {
  const ast = (code) => ({
    type: "Program",
    body: [code],
  });
  const id = (name) => ({ type: "Identifier", name });
  assert.deepEqual(
    [
      ...namesInAst(
        ast({ type: "NewExpression", callee: id("URL"), arguments: [] }),
        ["URL", "URLSearchParams"],
      ),
    ],
    ["URL"],
  );
  assert.deepEqual(
    [
      ...namesInAst(
        ast({
          type: "MemberExpression",
          computed: false,
          object: id("globalThis"),
          property: id("URLSearchParams"),
        }),
        ["URL", "URLSearchParams"],
      ),
    ],
    ["URLSearchParams"],
  );
  assert.deepEqual(
    [
      ...namesInAst(
        ast({
          type: "MemberExpression",
          computed: true,
          object: id("self"),
          property: { type: "Literal", value: "URL" },
        }),
        ["URL"],
      ),
    ],
    ["URL"],
  );
  assert.equal(
    namesInAst(ast({ type: "Literal", value: "new URL(x)" }), ["URL"]).size,
    0,
  );
});

test("globalsUsed bundles the plugin and finds URL use, ignoring strings and dead code", async () => {
  const dir = mkdtempSync(path.join(tmpdir(), "peck-globals-"));
  try {
    const write = (name, src) => {
      writeFileSync(path.join(dir, name), src);
      return path.join(dir, name);
    };
    write(
      "lib.ts",
      "export const parse = (s: string) => new URL(s).host;\nexport const unused = () => new URLSearchParams('a=1');\n",
    );
    const named = write(
      "named.ts",
      "import { parse } from './lib';\nexport function handle(h: string, p: string) { return parse(p); }\n",
    );
    const viaGlobal = write(
      "global.ts",
      "export function handle(h: string, p: string) { const g: any = globalThis; return new g.URLSearchParams(p).toString(); }\n",
    );
    const strings = write(
      "strings.ts",
      "const PAGE = '<script>new URLSearchParams(location.search); new URL(x)</script>';\nexport function handle() { return PAGE; }\n",
    );
    const wanted = ["URL", "URLSearchParams"];
    assert.deepEqual([...(await globalsUsed(named, wanted))], ["URL"]);
    assert.deepEqual(
      [...(await globalsUsed(viaGlobal, wanted))],
      ["URLSearchParams"],
    );
    assert.equal((await globalsUsed(strings, wanted)).size, 0);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("string literals: plain and expression-free template literals count", () => {
  const program = {
    type: "Program",
    body: [
      { type: "Literal", value: "store_put" },
      { type: "Literal", value: 42 },
      {
        type: "TemplateLiteral",
        expressions: [],
        quasis: [{ value: { raw: "peckboard_log", cooked: "peckboard_log" } }],
      },
      {
        type: "TemplateLiteral",
        expressions: [{ type: "Identifier", name: "x" }],
        quasis: [
          { value: { raw: "store_", cooked: "store_" } },
          { value: { raw: "", cooked: "" } },
        ],
      },
      { type: "Identifier", name: "create_card" },
    ],
  };
  assert.deepEqual([...stringLiterals(program)].sort(), [
    "peckboard_log",
    "store_put",
  ]);
});

/** A slice of `peck-plugin imports` output for a manifest requesting
 * `store` and `cards` (hooks_only), not `http`. */
const TABLE = [
  ["store", "store-put", "store_put", "store", "allowed"],
  ["store", "store-get", "store_get", "store", "allowed"],
  ["http", "http-request", "http_request", "http", "not-requested"],
  ["cards", "create-card", "create_card", "cards", "hooks-only"],
  ["scope", "caller-scope", "caller_scope", null, "allowed"],
  ["log", "log", "log", null, "allowed"],
].map(([iface, func, legacy, capability, status]) => ({
  module: `peckboard:plugin/${iface}@1.0.0`,
  interface: iface,
  function: func,
  js: func,
  legacy,
  capability,
  status,
}));

test("host functions: names in the code and package.json, in contract order", () => {
  assert.equal(findFunction(TABLE, "peckboard_store_get").legacy, "store_get");
  assert.equal(findFunction(TABLE, "store#store-put").legacy, "store_put");
  assert.equal(findFunction(TABLE, "store#nope"), null);
  assert.deepEqual(
    referencedFunctions(
      new Set(["peckboard_store_get", "log", "unrelated", "store-put"]),
      TABLE,
    ).map((e) => e.legacy),
    ["store_get", "log"],
  );
  assert.deepEqual(
    resolveHostFunctions(TABLE, {
      literals: new Set(["store_get"]),
      extra: ["store#store-put", "peckboard_store_get"],
      always: ["log"],
    }),
    { functions: ["store_put", "store_get", "log"], problems: [] },
  );
  assert.deepEqual(resolveHostFunctions(TABLE), {
    functions: [],
    problems: [],
  });
});

test("host functions: an unrequested, hooks_only or unknown name fails", () => {
  const { problems } = resolveHostFunctions(TABLE, {
    literals: new Set(["create_card", "peckboard_http_request", "store_put"]),
    extra: ["nope"],
  });
  assert.deepEqual(problems, [
    "src code references host function 'http_request' (capability 'http'), which the manifest does not request",
    "src code references host function 'create_card' (capability 'cards'), which the manifest marks hooks_only",
    "package.json peckPlugin.imports lists 'nope', which is not a host function",
  ]);
  assert.match(
    resolveHostFunctions(TABLE, { extra: ["http#http-request"] }).problems[0],
    /^package\.json peckPlugin\.imports lists host function 'http_request' \(capability 'http'\), which the manifest does not request$/,
  );
  assert.match(
    resolveHostFunctions(TABLE, { extra: "store_put" }).problems[0],
    /must be a list/,
  );
});

const SDK_INDEX = fileURLToPath(new URL("../src/index.js", import.meta.url))
  .split(path.sep)
  .join("/");

test("analyzeBundle: the plugin's literals and those of the SDK helpers it uses; unused helpers are tree-shaken", async () => {
  const dir = mkdtempSync(path.join(tmpdir(), "peck-imports-"));
  try {
    const entry = path.join(dir, "index.ts");
    writeFileSync(
      entry,
      `import { hostCall, getSetting } from ${JSON.stringify(SDK_INDEX)};
const KEY = \`peckboard_store_get\`;
export function handle(h: string, p: string) {
  hostCall("store_put", { k: getSetting("a") });
  return hostCall(KEY, {});
}
export function unused() { return hostCall("create_card", {}); }
`,
    );
    const { literals, globals } = await analyzeBundle(entry, ["URL"]);
    assert.equal(globals.size, 0);
    const table = [
      ...TABLE,
      { legacy: "get_plugin_setting", status: "allowed" },
    ];
    assert.deepEqual(
      referencedFunctions(literals, table)
        .map((e) => e.legacy)
        .sort(),
      // `unused` is an entry export, so it stays: entry exports are kept.
      ["create_card", "get_plugin_setting", "store_get", "store_put"],
    );
    // SDK helpers the plugin does not use are tree-shaken with their names.
    assert.ok(!literals.has("http_request"));
    assert.ok(!literals.has("caller_scope"));
    assert.ok(!literals.has("granted_network"));
    assert.ok(!literals.has("log"));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("analyzeBundle: networkGrant names granted_network only when the plugin uses it", async () => {
  const dir = mkdtempSync(path.join(tmpdir(), "peck-imports-"));
  try {
    const entry = path.join(dir, "index.ts");
    writeFileSync(
      entry,
      `import { networkGrant } from ${JSON.stringify(SDK_INDEX)};
export function handle(h: string, p: string) {
  return networkGrant().origins.join(",");
}
`,
    );
    const { literals } = await analyzeBundle(entry, []);
    const table = [...TABLE, { legacy: "granted_network", status: "allowed" }];
    assert.deepEqual(
      referencedFunctions(literals, table).map((e) => e.legacy),
      ["granted_network"],
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the QuickJS prelude needs exactly PRELUDE_FUNCTIONS", async () => {
  const globalsJs = fileURLToPath(
    new URL("../src/globals.js", import.meta.url),
  );
  const { literals } = await analyzeBundle(globalsJs, []);
  const named = referencedFunctions(literals, TABLE).map((e) => e.legacy);
  assert.deepEqual(named, PRELUDE_FUNCTIONS);
});

/** Run build.mjs in a temporary project with a stand-in `peck-plugin`
 * whose `imports` prints `TABLE`. */
function buildProject(source, packageJson, args) {
  const dir = mkdtempSync(path.join(tmpdir(), "peck-build-imports-"));
  mkdirSync(path.join(dir, "src"));
  writeFileSync(path.join(dir, "manifest.json"), '{"id":"x"}');
  writeFileSync(path.join(dir, "src/index.ts"), source);
  if (packageJson)
    writeFileSync(path.join(dir, "package.json"), JSON.stringify(packageJson));
  const fake = path.join(dir, "fake-peck-plugin.mjs");
  writeFileSync(
    fake,
    `#!${process.execPath}
if (process.argv[2] !== "imports") process.exit(3);
process.stdout.write(${JSON.stringify(JSON.stringify(TABLE))});
`,
  );
  chmodSync(fake, 0o755);
  const build = fileURLToPath(new URL("../bin/build.mjs", import.meta.url));
  const r = spawnSync(
    process.execPath,
    [build, "--peck-plugin", fake, ...args],
    { cwd: dir, encoding: "utf8" },
  );
  return { r, dir };
}

test(
  "peck-plugin-build --list-imports prints the named functions, or fails on an unrequested one",
  { skip: process.platform === "win32" },
  () => {
    const sdk = JSON.stringify(SDK_INDEX);
    const ok = buildProject(
      `import { hostCall } from ${sdk};
export function handle() { return hostCall("store_get", {}); }
`,
      { peckPlugin: { imports: ["store_put"] } },
      ["--list-imports"],
    );
    try {
      assert.equal(ok.r.status, 0, ok.r.stderr);
      assert.match(
        ok.r.stdout,
        /^peck-plugin-build: imported host functions: store_put, store_get, log$/m,
      );
      assert.ok(!existsSync(path.join(ok.dir, ".peck-build")));
    } finally {
      rmSync(ok.dir, { recursive: true, force: true });
    }
    const bad = buildProject(
      `import { hostCall } from ${sdk};
export function handle() { return hostCall("create_card", {}); }
`,
      null,
      ["--list-imports", "--backend", "starlingmonkey"],
    );
    try {
      assert.equal(bad.r.status, 1, bad.r.stdout);
      assert.match(
        bad.r.stderr,
        /peck-plugin-build: src code references host function 'create_card' \(capability 'cards'\), which the manifest marks hooks_only/,
      );
    } finally {
      rmSync(bad.dir, { recursive: true, force: true });
    }
  },
);

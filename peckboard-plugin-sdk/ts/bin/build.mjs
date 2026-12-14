#!/usr/bin/env node
// peck-plugin-build: build a TypeScript / JavaScript Peckboard plugin into a
// packed WebAssembly component.
//
//   peck-plugin-build [--entry src/index.ts] [--manifest manifest.json]
//                     [--out dist/<id>.wasm] [--peck-plugin <path>]
//                     [--backend starlingmonkey|quickjs] [--keep]
//                     [--list-imports]
//
// Steps (all inside `<project>/.peck-build/`, removed afterwards unless
// `--keep`):
//   1. `peck-plugin imports <manifest>`: every contract function and whether
//      the manifest allows it (`allowed`, `not-requested`, `hooks-only`).
//   2. Bundle the plugin entry once with Rolldown (`globals-use.mjs`) and
//      read its string literals: a function is imported only when the code
//      names it (`hostCall("store_put", …)`, or an SDK helper such as
//      `getSetting`, whose literal is bundled in), or `"peckPlugin":
//      {"imports": […]}` in `package.json` lists it (names built at run
//      time). A named function the manifest does not request, or marks
//      `hooks_only`, stops the build (`host-functions.mjs`). The QuickJS
//      prelude always adds `log` (its `console`). `--list-imports` prints
//      the result and stops here.
//   3. `peck-plugin wit <manifest> -o .peck-build/wit --functions <names>`:
//      the contract world narrowed to exactly those functions (plus
//      `wasi:random/random`), and `imports.json`.
//   4. Generate `.peck-build/entry.ts`: imports exactly those contract
//      functions, registers them for `hostCall`, and exports `setup`,
//      `handle`, `shutdown` around the plugin's entry module. For QuickJS
//      also `.peck-build/prelude.ts`, imported first: the SDK's globals
//      (`src/globals.js`) backed by the world's `wasi:random/random`, plus
//      the `URL` / `URLSearchParams` shims only when the plugin's bundle
//      names them (the same bundle as step 2; the `URL` shim is about 4 MB).
//   5. `jco componentize` with the chosen JavaScript engine (see
//      `BACKENDS`; the `ts-toolchain` experiment measured both).
//   6. `peck-plugin pack` (embeds the manifest, runs every static check).
//
// The backend is taken from `--backend`, then `"peckPlugin": {"backend"}`
// in the project's `package.json`, then `DEFAULT_BACKEND`.
//
// `peck-plugin` is taken from `--peck-plugin`, then `$PECK_PLUGIN`, then
// `PATH`. Install it with
// `cargo install --git https://github.com/PeckBoard/peckboard --tag <sdk tag> peckboard-plugin-tool`.

import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

import { BACKENDS, DEFAULT_BACKEND, PRELUDE_BACKENDS } from "./backends.mjs";
import { entrySource, preludeSource } from "./entry.mjs";
import { analyzeBundle } from "./globals-use.mjs";
import { PRELUDE_FUNCTIONS, resolveHostFunctions } from "./host-functions.mjs";

// Optional QuickJS globals: name → the SDK module whose default export it is.
const OPTIONAL_SHIMS = {
  URL: "url.js",
  URLSearchParams: "url-search-params.js",
};

const require = createRequire(import.meta.url);

function usage(msg) {
  if (msg) console.error(`peck-plugin-build: ${msg}`);
  console.error(
    "usage: peck-plugin-build [--entry src/index.ts] [--manifest manifest.json] [--out dist/<id>.wasm] [--peck-plugin <path>] [--backend starlingmonkey|quickjs] [--keep] [--list-imports]",
  );
  process.exit(2);
}

function parseArgs(argv) {
  const opts = {
    entry: "src/index.ts",
    manifest: "manifest.json",
    out: null,
    peckPlugin: null,
    keep: false,
    backend: null,
    listImports: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) usage(`${a} needs a value`);
      return argv[++i];
    };
    if (a === "--entry") opts.entry = next();
    else if (a === "--manifest") opts.manifest = next();
    else if (a === "--out" || a === "-o") opts.out = next();
    else if (a === "--peck-plugin") opts.peckPlugin = next();
    else if (a === "--backend") opts.backend = next();
    else if (a === "--keep") opts.keep = true;
    else if (a === "--list-imports") opts.listImports = true;
    else if (a === "--help" || a === "-h") usage();
    else usage(`unknown argument '${a}'`);
  }
  return opts;
}

function run(cmd, args, what) {
  const r = spawnSync(cmd, args, { stdio: "inherit" });
  if (r.error) {
    console.error(`peck-plugin-build: ${what}: ${r.error.message}`);
    process.exit(1);
  }
  if (r.status !== 0) {
    console.error(`peck-plugin-build: ${what} failed (exit ${r.status})`);
    process.exit(1);
  }
}

/** `peck-plugin imports <manifest>`: every contract function and its status. */
function functionTable(peckPlugin, manifestPath) {
  const r = spawnSync(peckPlugin, ["imports", manifestPath], {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "inherit"],
    maxBuffer: 16 * 1024 * 1024,
  });
  if (r.error) {
    console.error(`peck-plugin-build: peck-plugin imports: ${r.error.message}`);
    process.exit(1);
  }
  if (r.status !== 0) {
    console.error(
      `peck-plugin-build: peck-plugin imports failed (exit ${r.status}); update ${peckPlugin} to the SDK's tag if it does not know 'imports'`,
    );
    process.exit(1);
  }
  return JSON.parse(r.stdout);
}

function jcoBin() {
  // jco's `exports` hide `package.json`; find the package root from its main
  // entry instead.
  let dir = path.dirname(require.resolve("@bytecodealliance/jco"));
  for (;;) {
    const pkgPath = path.join(dir, "package.json");
    if (existsSync(pkgPath)) {
      const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
      if (pkg.name === "@bytecodealliance/jco") {
        const bin = typeof pkg.bin === "string" ? pkg.bin : pkg.bin.jco;
        return path.join(dir, bin);
      }
    }
    const up = path.dirname(dir);
    if (up === dir) throw new Error("@bytecodealliance/jco not found");
    dir = up;
  }
}

/** The `peckPlugin` section of the project's `package.json`, or `{}`. */
function projectConfig(root) {
  const pkgPath = path.join(root, "package.json");
  if (!existsSync(pkgPath)) return {};
  const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
  return pkg.peckPlugin ?? {};
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const root = process.cwd();
  const manifestPath = path.resolve(root, opts.manifest);
  const entryPath = path.resolve(root, opts.entry);
  if (!existsSync(manifestPath)) usage(`${opts.manifest} not found`);
  if (!existsSync(entryPath)) usage(`${opts.entry} not found`);
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  const out = path.resolve(
    root,
    opts.out ?? path.join("dist", `${manifest.id}.wasm`),
  );
  const peckPlugin =
    opts.peckPlugin ?? process.env.PECK_PLUGIN ?? "peck-plugin";
  const config = projectConfig(root);
  const backend = opts.backend ?? config.backend ?? DEFAULT_BACKEND;
  if (!Object.hasOwn(BACKENDS, backend))
    usage(
      `unknown backend '${backend}' (one of: ${Object.keys(BACKENDS).join(", ")})`,
    );
  const withPrelude = PRELUDE_BACKENDS.has(backend);

  const table = functionTable(peckPlugin, manifestPath);
  const { globals: used, literals } = await analyzeBundle(
    entryPath,
    withPrelude ? Object.keys(OPTIONAL_SHIMS) : [],
  );
  const { functions, problems } = resolveHostFunctions(table, {
    literals,
    extra: config.imports ?? [],
    always: withPrelude ? PRELUDE_FUNCTIONS : [],
  });
  if (problems.length) {
    for (const p of problems) console.error(`peck-plugin-build: ${p}`);
    console.error(
      "peck-plugin-build: request the capability in manifest.json (and leave it out of hooks_only), or remove the name from the code / peckPlugin.imports",
    );
    process.exit(1);
  }
  console.log(
    `peck-plugin-build: imported host functions: ${functions.length ? functions.join(", ") : "none"}`,
  );
  if (opts.listImports) return;

  const work = path.join(root, ".peck-build");
  rmSync(work, { recursive: true, force: true });
  mkdirSync(work, { recursive: true });
  mkdirSync(path.dirname(out), { recursive: true });

  const witDir = path.join(work, "wit");
  run(
    peckPlugin,
    ["wit", manifestPath, "-o", witDir, "--functions", functions.join(",")],
    "peck-plugin wit",
  );
  const imports = JSON.parse(
    readFileSync(path.join(witDir, "imports.json"), "utf8"),
  );

  let rel = path.relative(work, entryPath).split(path.sep).join("/");
  if (!rel.startsWith(".")) rel = `./${rel}`;
  let prelude = null;
  if (withPrelude) {
    const witText = readFileSync(path.join(witDir, "plugin.wit"), "utf8");
    const random = /^\s*import (wasi:random\/random@[0-9.]+);/m.exec(witText);
    if (!random) {
      console.error(
        `peck-plugin-build: ${peckPlugin} wit did not import wasi:random/random; update peck-plugin to the SDK's tag`,
      );
      process.exit(1);
    }
    const sdkSrc = (name) =>
      fileURLToPath(new URL(`../src/${name}`, import.meta.url))
        .split(path.sep)
        .join("/");
    const shims = Object.fromEntries(
      [...used].sort().map((n) => [n, sdkSrc(OPTIONAL_SHIMS[n])]),
    );
    console.log(
      `peck-plugin-build: optional QuickJS globals: ${used.size ? [...used].sort().join(", ") : "none"}`,
    );
    writeFileSync(
      path.join(work, "prelude.ts"),
      preludeSource(random[1], sdkSrc("globals.js"), shims),
    );
    prelude = "./prelude.ts";
  }
  const entry = path.join(work, "entry.ts");
  writeFileSync(entry, entrySource(imports, rel, { prelude }));

  const component = path.join(work, "component.wasm");
  run(
    process.execPath,
    [
      jcoBin(),
      "componentize",
      entry,
      "--wit",
      witDir,
      "--world-name",
      "plugin",
      "-o",
      component,
      ...BACKENDS[backend],
    ],
    `jco componentize (${backend})`,
  );
  run(
    peckPlugin,
    ["pack", component, manifestPath, "-o", out],
    "peck-plugin pack",
  );
  if (!opts.keep) rmSync(work, { recursive: true, force: true });
}

await main();

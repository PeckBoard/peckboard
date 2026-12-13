#!/usr/bin/env node
// peck-plugin-build: build a TypeScript / JavaScript Peckboard plugin into a
// packed WebAssembly component.
//
//   peck-plugin-build [--entry src/index.ts] [--manifest manifest.json]
//                     [--out dist/<id>.wasm] [--peck-plugin <path>]
//                     [--backend starlingmonkey|quickjs] [--keep]
//
// Steps (all inside `<project>/.peck-build/`, removed afterwards unless
// `--keep`):
//   1. `peck-plugin wit <manifest> -o .peck-build/wit`: the contract world
//      narrowed to the manifest's capabilities (plus `wasi:random/random`),
//      and `imports.json`.
//   2. Generate `.peck-build/entry.ts`: imports exactly those contract
//      functions, registers them for `hostCall`, and exports `setup`,
//      `handle`, `shutdown` around the plugin's entry module. For QuickJS
//      also `.peck-build/prelude.ts`, imported first: the SDK's globals
//      (`src/globals.js`) backed by the world's `wasi:random/random`, plus
//      the `URL` / `URLSearchParams` shims only when the plugin's bundle
//      names them (`globals-use.mjs`; the `URL` shim is about 4 MB).
//   3. `jco componentize` with the chosen JavaScript engine (see
//      `BACKENDS`; the `ts-toolchain` experiment measured both).
//   4. `peck-plugin pack` (embeds the manifest, runs every static check).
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
import { globalsUsed } from "./globals-use.mjs";

// Optional QuickJS globals: name → the SDK module whose default export it is.
const OPTIONAL_SHIMS = {
  URL: "url.js",
  URLSearchParams: "url-search-params.js",
};

const require = createRequire(import.meta.url);

function usage(msg) {
  if (msg) console.error(`peck-plugin-build: ${msg}`);
  console.error(
    "usage: peck-plugin-build [--entry src/index.ts] [--manifest manifest.json] [--out dist/<id>.wasm] [--peck-plugin <path>] [--backend starlingmonkey|quickjs] [--keep]",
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

function projectBackend(root) {
  const pkgPath = path.join(root, "package.json");
  if (!existsSync(pkgPath)) return null;
  const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
  return pkg.peckPlugin?.backend ?? null;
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
  const backend = opts.backend ?? projectBackend(root) ?? DEFAULT_BACKEND;
  if (!Object.hasOwn(BACKENDS, backend))
    usage(
      `unknown backend '${backend}' (one of: ${Object.keys(BACKENDS).join(", ")})`,
    );

  const work = path.join(root, ".peck-build");
  rmSync(work, { recursive: true, force: true });
  mkdirSync(work, { recursive: true });
  mkdirSync(path.dirname(out), { recursive: true });

  const witDir = path.join(work, "wit");
  run(peckPlugin, ["wit", manifestPath, "-o", witDir], "peck-plugin wit");
  const imports = JSON.parse(
    readFileSync(path.join(witDir, "imports.json"), "utf8"),
  );

  let rel = path.relative(work, entryPath).split(path.sep).join("/");
  if (!rel.startsWith(".")) rel = `./${rel}`;
  let prelude = null;
  if (PRELUDE_BACKENDS.has(backend)) {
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
    const used = await globalsUsed(entryPath, Object.keys(OPTIONAL_SHIMS));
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

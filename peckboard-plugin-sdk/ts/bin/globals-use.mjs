// What a plugin's bundled code uses. `peck-plugin-build` bundles the plugin
// entry once with Rolldown (the bundler jco uses; tree-shaken, the contract
// and WASI interfaces external, the SDK package bundled in) and parses the
// result. The same syntax tree answers two questions:
//
// - Optional QuickJS globals: each name counts as an identifier or a
//   property (`URL`, `new URL(…)`, `globalThis.URL`, `{ URL }`); string
//   contents do not count. Only the globals found get their SDK shim in the
//   prelude: the `URL` shim carries the IDNA tables and costs about 4 MB of
//   component. A lookup the syntax tree cannot see
//   (`globalThis["U" + "RL"]`) finds no `URL`; such a plugin names it once
//   (`void URL;`) to get the shim.
// - Host functions: every string literal (and template literal without
//   expressions). `host-functions.mjs` matches them against the contract's
//   legacy names (`"store_put"`, `"peckboard_store_put"`), so the component
//   imports only the functions the code names. SDK helpers the plugin uses
//   (`getSetting` → `"get_plugin_setting"`) are bundled in and contribute
//   their own literals; unused ones are tree-shaken away.

import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

const require = createRequire(import.meta.url);

/** Rolldown as jco resolves it (it is jco's dependency, not the SDK's). */
async function rolldownModules() {
  const fromJco = createRequire(require.resolve("@bytecodealliance/jco"));
  const load = (spec) => import(pathToFileURL(fromJco.resolve(spec)).href);
  const [{ rolldown }, { parseAst }] = await Promise.all([
    load("rolldown"),
    load("rolldown/parseAst"),
  ]);
  return { rolldown, parseAst };
}

/**
 * Names in `wanted` that appear as an identifier or a non-computed property
 * name (or a computed one written as a string literal) in `program`.
 * @param {object} program an ESTree `Program`
 * @param {string[]} wanted
 * @returns {Set<string>}
 */
export function namesInAst(program, wanted) {
  const want = new Set(wanted);
  const found = new Set();
  const stack = [program];
  while (stack.length) {
    const node = stack.pop();
    if (!node || typeof node !== "object") continue;
    if (Array.isArray(node)) {
      for (const n of node) stack.push(n);
      continue;
    }
    if (
      (node.type === "Identifier" ||
        node.type === "IdentifierReference" ||
        node.type === "IdentifierName") &&
      want.has(node.name)
    )
      found.add(node.name);
    if (
      node.type === "MemberExpression" &&
      node.computed &&
      node.property?.type === "Literal" &&
      want.has(node.property.value)
    )
      found.add(node.property.value);
    for (const [k, v] of Object.entries(node))
      if (k !== "type" && v && typeof v === "object") stack.push(v);
  }
  return found;
}

/**
 * Every string literal, and every template literal without expressions, in
 * `program`.
 * @param {object} program an ESTree `Program`
 * @returns {Set<string>}
 */
export function stringLiterals(program) {
  const found = new Set();
  const stack = [program];
  while (stack.length) {
    const node = stack.pop();
    if (!node || typeof node !== "object") continue;
    if (Array.isArray(node)) {
      for (const n of node) stack.push(n);
      continue;
    }
    if (node.type === "Literal" && typeof node.value === "string")
      found.add(node.value);
    if (
      node.type === "TemplateLiteral" &&
      node.expressions?.length === 0 &&
      node.quasis?.length === 1
    ) {
      const v = node.quasis[0].value;
      found.add(v?.cooked ?? v?.raw);
    }
    for (const [k, v] of Object.entries(node))
      if (k !== "type" && v && typeof v === "object") stack.push(v);
  }
  return found;
}

/**
 * Bundle the plugin once and read what it uses.
 * @param {string} entryPath the plugin's entry module
 * @param {string[]} wanted global names, e.g. `["URL", "URLSearchParams"]`
 * @returns {Promise<{globals: Set<string>, literals: Set<string>}>} the
 *   names in `wanted` the bundle uses, and its string literals
 */
export async function analyzeBundle(entryPath, wanted) {
  const { rolldown, parseAst } = await rolldownModules();
  const bundle = await rolldown({
    input: entryPath,
    external: [/^peckboard:plugin\//, /^wasi:/, /^node:/],
    platform: "node",
    logLevel: "silent",
  });
  try {
    const { output } = await bundle.generate({ format: "esm" });
    const globals = new Set();
    const literals = new Set();
    for (const chunk of output) {
      if (chunk.type !== "chunk") continue;
      const program = parseAst(chunk.code);
      for (const n of namesInAst(program, wanted)) globals.add(n);
      for (const s of stringLiterals(program)) literals.add(s);
    }
    return { globals, literals };
  } finally {
    await bundle.close();
  }
}

/**
 * The names in `wanted` the bundled plugin uses.
 * @param {string} entryPath the plugin's entry module
 * @param {string[]} wanted global names, e.g. `["URL", "URLSearchParams"]`
 * @returns {Promise<Set<string>>}
 */
export async function globalsUsed(entryPath, wanted) {
  return (await analyzeBundle(entryPath, wanted)).globals;
}

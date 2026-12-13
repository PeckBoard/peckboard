// Which optional QuickJS globals a plugin uses. `peck-plugin-build` bundles
// the plugin entry once with Rolldown (the bundler jco uses; tree-shaken, the
// contract and WASI interfaces external), parses the result and looks for
// each name as an identifier or a property (`URL`, `new URL(…)`,
// `globalThis.URL`, `{ URL }`); string contents do not count. Only the
// globals found get their SDK shim in the prelude: the `URL` shim carries the
// IDNA tables and costs about 4 MB of component.
//
// A lookup the syntax tree cannot see (`globalThis["U" + "RL"]`) finds no
// `URL`; such a plugin names it once (`void URL;`) to get the shim.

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
 * The names in `wanted` the bundled plugin uses.
 * @param {string} entryPath the plugin's entry module
 * @param {string[]} wanted global names, e.g. `["URL", "URLSearchParams"]`
 * @returns {Promise<Set<string>>}
 */
export async function globalsUsed(entryPath, wanted) {
  const { rolldown, parseAst } = await rolldownModules();
  const bundle = await rolldown({
    input: entryPath,
    external: [/^peckboard:plugin\//, /^wasi:/, /^node:/],
    platform: "node",
    logLevel: "silent",
  });
  try {
    const { output } = await bundle.generate({ format: "esm" });
    const found = new Set();
    for (const chunk of output) {
      if (chunk.type !== "chunk") continue;
      for (const n of namesInAst(parseAst(chunk.code), wanted)) found.add(n);
    }
    return found;
  } finally {
    await bundle.close();
  }
}

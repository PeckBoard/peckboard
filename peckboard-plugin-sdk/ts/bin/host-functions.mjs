// Which contract functions a plugin's component imports. Plugins call host
// functions by name (`hostCall("store_put", …)`), so `peck-plugin-build`
// imports a function only when the bundled code names it: a string literal
// (or a template literal without expressions) equal to its legacy name or
// `peckboard_<legacy>` (`globals-use.mjs` collects them). Names built at
// run time are listed under `"peckPlugin": {"imports": […]}` in the
// project's `package.json`. A named function whose capability the manifest
// does not request, or marks `hooks_only`, fails the build.
//
// `table` is `peck-plugin imports <manifest>`'s output: every contract
// function with `interface`, `function`, `legacy`, `capability` and
// `status` (`allowed`, `not-requested` or `hooks-only`).

/** Functions the QuickJS prelude needs whatever the plugin names: its
 * `console` writes through the SDK's `log`. */
export const PRELUDE_FUNCTIONS = ["log"];

/**
 * A table entry by name: `interface#function` or a legacy name (`store_put`,
 * `peckboard_store_put`).
 * @param {{interface: string, function: string, legacy: string}[]} table
 * @param {string} name
 */
export function findFunction(table, name) {
  const hash = name.indexOf("#");
  if (hash >= 0) {
    const iface = name.slice(0, hash);
    const func = name.slice(hash + 1);
    return (
      table.find((e) => e.interface === iface && e.function === func) ?? null
    );
  }
  const legacy = name.startsWith("peckboard_")
    ? name.slice("peckboard_".length)
    : name;
  return table.find((e) => e.legacy === legacy) ?? null;
}

/**
 * Table entries whose legacy name, bare or `peckboard_`-prefixed, is one of
 * `literals`, in table order.
 * @param {Set<string>} literals
 * @param {{legacy: string}[]} table
 */
export function referencedFunctions(literals, table) {
  return table.filter(
    (e) => literals.has(e.legacy) || literals.has(`peckboard_${e.legacy}`),
  );
}

/**
 * The functions to import: those the code names, those listed in
 * `package.json` and `always`. Every problem is reported.
 * @param {object[]} table `peck-plugin imports` output
 * @param {{literals?: Set<string>, extra?: unknown, always?: string[]}} sources
 *   `extra`: the value of `peckPlugin.imports`
 * @returns {{functions: string[], problems: string[]}} legacy names in
 *   contract order, and the reasons the build must stop
 */
export function resolveHostFunctions(
  table,
  { literals = new Set(), extra = [], always = [] } = {},
) {
  const problems = [];
  const chosen = new Set();
  const take = (entry, what) => {
    const cap = entry.capability;
    if (entry.status === "allowed") chosen.add(entry.legacy);
    else if (entry.status === "hooks-only")
      problems.push(
        `${what} host function '${entry.legacy}' (capability '${cap}'), which the manifest marks hooks_only`,
      );
    else
      problems.push(
        `${what} host function '${entry.legacy}' (capability '${cap}'), which the manifest does not request`,
      );
  };
  for (const e of referencedFunctions(literals, table))
    take(e, "src code references");
  if (!Array.isArray(extra) || extra.some((n) => typeof n !== "string")) {
    problems.push(
      "package.json peckPlugin.imports must be a list of host-function names",
    );
  } else {
    for (const name of extra) {
      const e = findFunction(table, name);
      if (e) take(e, "package.json peckPlugin.imports lists");
      else
        problems.push(
          `package.json peckPlugin.imports lists '${name}', which is not a host function`,
        );
    }
  }
  for (const name of always) {
    const e = findFunction(table, name);
    if (e?.status === "allowed") chosen.add(e.legacy);
  }
  return {
    functions: table.filter((e) => chosen.has(e.legacy)).map((e) => e.legacy),
    problems,
  };
}

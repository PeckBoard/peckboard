// Merged into jco's bundle configuration by peck-plugin-build for the QuickJS
// backend: the base rules (contract and WASI interfaces are component
// imports), plus globals QuickJS lacks and plugins use. Injection is
// demand-driven: a module is bundled only when the code names its global.
// - `console`: writes to the Peckboard log (jco's fallback would import
//   `jco:node/console`, which Peckboard never links).
// - `URL`, `URLSearchParams`: WHATWG implementations from `whatwg-url`
//   (jco's `node:url` has them too, but drags in `wasi:cli/environment` and
//   about 6 MB).
import { fileURLToPath } from "node:url";

import base from "./rolldown.config.mjs";

const sdk = (name) => fileURLToPath(new URL(`../src/${name}`, import.meta.url));

export default {
  ...base,
  transform: {
    inject: {
      console: [sdk("console.js"), "default"],
      URL: [sdk("url.js"), "default"],
      URLSearchParams: [sdk("url-search-params.js"), "default"],
    },
  },
};

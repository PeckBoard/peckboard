// Merged into jco's bundle configuration by peck-plugin-build: contract and
// WASI interfaces are component imports, not modules to bundle.
export default {
  external: [/^peckboard:plugin\//, /^wasi:/],
};

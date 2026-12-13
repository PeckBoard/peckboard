// `npm pack` / `npm publish` hook: copy the contract WIT (`../wit`) into the
// package so the tarball is self-contained.
import { cpSync, existsSync, rmSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const pkg = path.resolve(here, "..");
const src = path.resolve(pkg, "..", "wit");
const dst = path.join(pkg, "wit");

if (!existsSync(path.join(src, "plugin.wit"))) {
  console.error(`prepack: ${src}/plugin.wit not found`);
  process.exit(1);
}
rmSync(dst, { recursive: true, force: true });
cpSync(src, dst, { recursive: true });
console.log(`prepack: copied ${src} -> ${dst}`);

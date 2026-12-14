#!/usr/bin/env node
// Downloads one plugin component named in a registry-v2 index and checks its
// SHA-256 against the index entry, for scripts/plugin-smoke.mjs (CI:
// .github/workflows/plugin-smoke-real.yml). Node 20+, no npm deps.
//
//   node scripts/plugin-smoke-registry.mjs <registry-url> <plugin-id> <out-dir>
//
// <registry-url>  a registry-v2 index ({"schema_version": 2, "plugins":
//                 [{"id", "version", "url", "sha256", ...}]}), https: (or
//                 file: for local tests; a file: index may name file:
//                 components, an https: one only https: components).
// <plugin-id>     must match ^[a-z0-9][a-z0-9-]*$ and name exactly one entry.
// <out-dir>       created; the component is written to <out-dir>/<id>.wasm
//                 only after its SHA-256 matched.
//
// Prints the component's path on stdout (nothing else); errors go to stderr
// with exit 1, wrong arguments exit 2. Downloads are capped at 64 MiB, as the
// server caps registry downloads.

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const ID_RE = /^[a-z0-9][a-z0-9-]*$/;
const SHA_RE = /^[0-9a-f]{64}$/;
export const MAX_BYTES = 64 * 1024 * 1024;

async function readUrl(url, fetchImpl, what) {
  let u;
  try {
    u = new URL(url);
  } catch {
    throw new Error(`${what}: not a URL: ${url}`);
  }
  if (u.protocol === "file:") {
    const p = fileURLToPath(u);
    const size = fs.statSync(p).size;
    if (size > MAX_BYTES) throw new Error(`${what}: larger than 64 MiB`);
    return fs.readFileSync(p);
  }
  if (u.protocol !== "https:") {
    throw new Error(`${what}: only https: URLs are accepted: ${url}`);
  }
  const res = await fetchImpl(url, { redirect: "follow" });
  if (!res.ok) throw new Error(`${what}: GET ${url}: HTTP ${res.status}`);
  const len = Number(res.headers?.get?.("content-length") ?? 0);
  if (len > MAX_BYTES) throw new Error(`${what}: larger than 64 MiB`);
  const buf = Buffer.from(await res.arrayBuffer());
  if (buf.length > MAX_BYTES) throw new Error(`${what}: larger than 64 MiB`);
  return buf;
}

// Returns {path, version, sha256} of the verified component.
export async function fetchComponent({
  registryUrl,
  id,
  outDir,
  fetchImpl = globalThis.fetch,
}) {
  if (typeof id !== "string" || !ID_RE.test(id)) {
    throw new Error(`bad plugin id ${JSON.stringify(id)}: want ${ID_RE}`);
  }
  const raw = await readUrl(registryUrl, fetchImpl, "registry");
  const registryProtocol = new URL(registryUrl).protocol;
  let index;
  try {
    index = JSON.parse(raw.toString("utf8"));
  } catch (e) {
    throw new Error(`registry: not JSON: ${e.message}`);
  }
  if (index?.schema_version !== 2 || !Array.isArray(index.plugins)) {
    throw new Error(
      `registry: not a registry-v2 index (schema_version ${index?.schema_version})`,
    );
  }
  const entries = index.plugins.filter((p) => p?.id === id);
  if (entries.length === 0) throw new Error(`registry: no plugin ${id}`);
  if (entries.length > 1) throw new Error(`registry: ${id} listed twice`);
  const entry = entries[0];
  const want = String(entry.sha256 ?? "").toLowerCase();
  if (!SHA_RE.test(want)) {
    throw new Error(`registry: ${id} has no valid sha256`);
  }
  if (typeof entry.url !== "string") {
    throw new Error(`registry: ${id} has no url`);
  }
  const componentUrl = new URL(entry.url, registryUrl);
  if (componentUrl.protocol === "file:" && registryProtocol !== "file:") {
    throw new Error(`registry: ${id} url is file: in a remote index`);
  }
  const bytes = await readUrl(componentUrl.href, fetchImpl, `component ${id}`);
  const got = crypto.createHash("sha256").update(bytes).digest("hex");
  if (got !== want) {
    throw new Error(
      `component ${id}: SHA-256 mismatch: registry ${want}, downloaded ${got}`,
    );
  }
  fs.mkdirSync(outDir, { recursive: true });
  const out = path.join(outDir, `${id}.wasm`);
  const tmp = `${out}.${process.pid}.part`;
  fs.writeFileSync(tmp, bytes);
  fs.renameSync(tmp, out);
  return { path: out, version: entry.version, sha256: got };
}

async function main(argv) {
  if (argv.length !== 3) {
    console.error(
      "usage: node scripts/plugin-smoke-registry.mjs <registry-url> <plugin-id> <out-dir>",
    );
    return 2;
  }
  const [registryUrl, id, outDir] = argv;
  try {
    const r = await fetchComponent({ registryUrl, id, outDir });
    console.error(`${id} ${r.version}: sha256 ${r.sha256} ok`);
    console.log(r.path);
    return 0;
  } catch (e) {
    console.error(`plugin-smoke-registry: ${e.message}`);
    return 1;
  }
}

if (
  process.argv[1] &&
  path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)
) {
  main(process.argv.slice(2)).then((code) => process.exit(code));
}

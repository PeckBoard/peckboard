// node --test scripts/plugin-smoke-registry.test.mjs
// Run by .github/workflows/plugin-smoke-real.yml before the downloads.
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

import { fetchComponent } from "./plugin-smoke-registry.mjs";

const COMPONENT = Buffer.from("\0asm fake component bytes");
const SHA = crypto.createHash("sha256").update(COMPONENT).digest("hex");

// A file: registry in a fresh temp dir naming `demo` with the given sha256.
function makeRegistry(t, { sha256 = SHA } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "smoke-registry-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const componentPath = path.join(dir, "demo.wasm");
  fs.writeFileSync(componentPath, COMPONENT);
  const index = {
    schema_version: 2,
    plugins: [
      {
        id: "demo",
        version: "1.0.0",
        url: pathToFileURL(componentPath).href,
        sha256,
      },
    ],
    mcp_servers: [],
  };
  const registryPath = path.join(dir, "registry-v2.json");
  fs.writeFileSync(registryPath, JSON.stringify(index));
  return {
    registryUrl: pathToFileURL(registryPath).href,
    outDir: path.join(dir, "out"),
  };
}

const noFetch = () => {
  throw new Error("fetch must not be called");
};

test("downloads a component whose SHA-256 matches", async (t) => {
  const { registryUrl, outDir } = makeRegistry(t);
  const r = await fetchComponent({
    registryUrl,
    id: "demo",
    outDir,
    fetchImpl: noFetch,
  });
  assert.equal(r.sha256, SHA);
  assert.equal(r.path, path.join(outDir, "demo.wasm"));
  assert.deepEqual(fs.readFileSync(r.path), COMPONENT);
});

test("refuses a SHA-256 mismatch and writes nothing", async (t) => {
  const { registryUrl, outDir } = makeRegistry(t, { sha256: "0".repeat(64) });
  await assert.rejects(
    fetchComponent({ registryUrl, id: "demo", outDir, fetchImpl: noFetch }),
    /SHA-256 mismatch/,
  );
  assert.equal(fs.existsSync(path.join(outDir, "demo.wasm")), false);
});

test("refuses an id the registry does not list", async (t) => {
  const { registryUrl, outDir } = makeRegistry(t);
  await assert.rejects(
    fetchComponent({ registryUrl, id: "other", outDir, fetchImpl: noFetch }),
    /no plugin other/,
  );
});

test("refuses a malformed id before reading the registry", async (t) => {
  const { registryUrl, outDir } = makeRegistry(t);
  for (const id of ["../demo", "Demo", "-demo", "demo;rm", "", "a/b"]) {
    await assert.rejects(
      fetchComponent({ registryUrl, id, outDir, fetchImpl: noFetch }),
      /bad plugin id/,
    );
  }
});

test("refuses a file: component named by a remote registry", async () => {
  const index = {
    schema_version: 2,
    plugins: [
      { id: "demo", version: "1.0.0", url: "file:///etc/passwd", sha256: SHA },
    ],
  };
  const fetchImpl = async () => new Response(JSON.stringify(index));
  await assert.rejects(
    fetchComponent({
      registryUrl: "https://registry.invalid/registry-v2.json",
      id: "demo",
      outDir: os.tmpdir(),
      fetchImpl,
    }),
    /file: in a remote index/,
  );
});

test("refuses a plain http registry", async () => {
  await assert.rejects(
    fetchComponent({
      registryUrl: "http://registry.invalid/registry-v2.json",
      id: "demo",
      outDir: os.tmpdir(),
      fetchImpl: noFetch,
    }),
    /only https: URLs/,
  );
});

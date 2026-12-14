#!/usr/bin/env node
// Plugin smoke harness: boots a scratch Peckboard, installs one plugin
// component from a local registry, grants it, and runs a scenario of MCP
// calls, HTTP requests and audit checks against it. Node 20+, no npm deps.
//
// Usage: node scripts/plugin-smoke.mjs <binary> <component.wasm> <scenario.json>
//   PLUGIN_SMOKE_KEEP=1  keep .scratch/plugin-smoke/<run>/ (server.log, data)
//
// Scenario (JSON):
//   plugin     manifest id of the component (must match its
//              `peckboard-manifest` custom section)
//   component  informational: the component path to pass on the command line
//   embedded   true: the plugin ships inside the binary. No registry download
//              and no grant; the harness only activates it
//              (POST /api/plugins/registry/install {id} → status "approved").
//   grant      optional Grant (peckboard-plugin-sdk/manifest `Grant`:
//              capabilities, network {hosts, origin_settings, loopback, lan},
//              exec_programs, paths [{prefix, mode}], ssh_hosts, secrets,
//              concurrency, allow_unsandboxed); omitted = everything requested
//   settings   optional {key: value} for PUT /api/plugins/<id>/settings
//   fixture    optional path (from the repository root) of an ES module
//              exporting `start()` → {url, requests, close()}: a local HTTP
//              server standing in for the remote service the plugin talks
//              to. Started before the server; its url is ${FIXTURE}.
//              `requests` is the array of requests it received. A fixture
//              may also return `vars` ({NAME: value}): each becomes ${NAME}
//              (for example the port and key of a local sshd).
//   steps      run in order; each has a `name` and one of:
//     mcp    {tool, arguments} → JSON-RPC `tools/call` on /mcp with the OAuth
//            client's bearer. Actual = the JSON-RPC `result`, plus
//            `result.json` = `content[0].text` parsed when it is JSON.
//            {method: "tools/list"} lists the tools instead.
//            `expect_error: true` wants a JSON-RPC error or an `isError`
//            result; the actual is then that error object ({code, message}).
//     http   {method, path, body?, headers?, auth = true} against the server.
//            Actual = {status, headers (lower-case names), body (JSON or text)}.
//     audit  {plugin?, expect, timeout_ms = 5000}: polls
//            GET /api/plugins/<id>/audit?limit=200; actual = `entries`.
//     sink   {expect, timeout_ms = 10000}: polls the requests the harness's
//            own HTTP server received under ${SINK}; actual =
//            [{method, path, headers, body}].
//     fixture {expect, timeout_ms = 10000}: polls the fixture's `requests`
//            the same way.
//     parallel {calls: [{mcp} | {http}, ...], repeat = 1, ok?, error?,
//            min_ok = 0, min_error = 0}: start every call at once (overlapping
//            calls on the plugin's instance pool) and wait for all. A call
//            is ok when it has no MCP error / its HTTP status is 2xx; each
//            ok result must match `ok` and each failed one `error` (the MCP
//            error object or the HTTP response); a failed call with no
//            `error` matcher fails the step. The burst is repeated up to
//            `repeat` times until at least `min_ok` calls succeeded and
//            `min_error` failed in one burst (e.g. a lease that only
//            contends when the calls really overlap). Actual =
//            {bursts, ok, error (totals over all bursts), last: [results]}.
//   and optionally:
//     expect  deep subset of the actual JSON (see Matchers)
//     save    {NAME: "dotted.path"}: keep a value of the actual as ${NAME}
//     until   on `mcp` / `http` steps: {timeout_ms = 10000} (or `true`):
//             repeat the call every 250 ms until `expect` matches or the
//             time is up, for state that settles asynchronously (an agent
//             run the plugin started, for example)
//
// Matchers: objects match key by key (extra actual keys are fine), arrays
// element by element by position, {"$contains": m} = some element matches m,
// {"$regex": "re"} = string matches, {"$exists": true|false},
// {"$length": n} = array or string of length n (n may be a "${VAR}").
//
// Strings in steps, `grant` and `settings` may use ${BASE} (server URL),
// ${REGISTRY} (the harness's HTTP server), ${SINK} (${REGISTRY}/sink),
// ${FIXTURE} (the scenario's fixture server, when it has one),
// ${FOLDER_ID} / ${WORK_DIR} (the folder the OAuth client is bound to),
// ${SESSION_ID} (the OAuth client's backing session), ${PLUGIN}, and names
// stored with `save`.

import { spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

// ── WebAssembly custom sections ─────────────────────────────────────────

/** Decode an unsigned LEB128 u32 at `off`; returns [value, next offset]. */
function readU32(buf, off) {
  let result = 0;
  let shift = 0;
  for (let i = 0; i < 5; i++) {
    if (off >= buf.length) throw new Error("truncated LEB128");
    const b = buf[off++];
    result += (b & 0x7f) * 2 ** shift;
    if ((b & 0x80) === 0) return [result, off];
    shift += 7;
  }
  throw new Error("LEB128 longer than 5 bytes");
}

/**
 * The payload of the top-level custom section `name` in a WebAssembly module
 * or component, or null. Only top-level sections are scanned (a component's
 * nested modules are opaque section payloads here).
 */
export function readCustomSection(bytes, name) {
  const buf = Buffer.from(bytes);
  if (buf.length < 8 || buf.readUInt32BE(0) !== 0x0061736d) {
    throw new Error("not a WebAssembly binary (bad magic)");
  }
  let off = 8;
  while (off < buf.length) {
    const id = buf[off++];
    let size;
    [size, off] = readU32(buf, off);
    const end = off + size;
    if (end > buf.length) throw new Error("section runs past the end");
    if (id === 0) {
      const [len, nameStart] = readU32(buf, off);
      const sectionName = buf.toString("utf8", nameStart, nameStart + len);
      if (sectionName === name) return buf.subarray(nameStart + len, end);
    }
    off = end;
  }
  return null;
}

/** The parsed `peckboard-manifest` JSON of a component. */
export function readManifest(bytes) {
  const section = readCustomSection(bytes, "peckboard-manifest");
  if (!section) throw new Error("no peckboard-manifest custom section");
  return JSON.parse(section.toString("utf8"));
}

// ── Matching ────────────────────────────────────────────────────────────

const isObj = (v) => v !== null && typeof v === "object" && !Array.isArray(v);

/** Mismatches of `actual` against the subset `expect` ([] = match). */
export function mismatches(expect, actual, at = "$") {
  if (isObj(expect) && "$exists" in expect) {
    return (actual !== undefined) === Boolean(expect.$exists)
      ? []
      : [`${at}: expected ${expect.$exists ? "present" : "absent"}`];
  }
  if (actual === undefined) return [`${at}: missing`];
  if (isObj(expect) && "$length" in expect) {
    const n = Number(expect.$length);
    if (!Array.isArray(actual) && typeof actual !== "string") {
      return [`${at}: expected an array or a string`];
    }
    return actual.length === n
      ? []
      : [`${at}: length ${actual.length} !== ${n}`];
  }
  if (isObj(expect) && "$regex" in expect) {
    if (typeof actual !== "string") return [`${at}: expected a string`];
    return new RegExp(expect.$regex).test(actual)
      ? []
      : [`${at}: ${JSON.stringify(actual)} !~ /${expect.$regex}/`];
  }
  if (isObj(expect) && "$contains" in expect) {
    if (!Array.isArray(actual)) return [`${at}: expected an array`];
    return actual.some((el) => mismatches(expect.$contains, el).length === 0)
      ? []
      : [`${at}: no element matches ${JSON.stringify(expect.$contains)}`];
  }
  if (Array.isArray(expect)) {
    if (!Array.isArray(actual)) return [`${at}: expected an array`];
    return expect.flatMap((e, i) => mismatches(e, actual[i], `${at}[${i}]`));
  }
  if (isObj(expect)) {
    if (!isObj(actual)) return [`${at}: expected an object`];
    return Object.keys(expect).flatMap((k) =>
      mismatches(expect[k], actual[k], `${at}.${k}`),
    );
  }
  return expect === actual
    ? []
    : [`${at}: ${JSON.stringify(actual)} !== ${JSON.stringify(expect)}`];
}

function pick(value, dotted) {
  return dotted
    .split(".")
    .filter(Boolean)
    .reduce((v, k) => (v == null ? undefined : v[k]), value);
}

function substitute(value, vars) {
  if (typeof value === "string") {
    return value.replace(/\$\{([A-Z0-9_]+)\}/g, (m, k) =>
      k in vars ? String(vars[k]) : m,
    );
  }
  if (Array.isArray(value)) return value.map((v) => substitute(v, vars));
  if (isObj(value)) {
    return Object.fromEntries(
      Object.entries(value).map(([k, v]) => [k, substitute(v, vars)]),
    );
  }
  return value;
}

// ── Process and network helpers ─────────────────────────────────────────

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function portFree(port) {
  return new Promise((resolve) => {
    const s = net.createServer();
    s.once("error", () => resolve(false));
    s.listen(port, "127.0.0.1", () => s.close(() => resolve(true)));
  });
}

async function pickPortPair() {
  for (let i = 0; i < 50; i++) {
    const p = 20000 + Math.floor(Math.random() * 9999);
    if ((await portFree(p)) && (await portFree(p + 1))) return p;
  }
  throw new Error("no free port pair in 20000-29999");
}

function trunc(v, n = 1500) {
  const s = typeof v === "string" ? v : JSON.stringify(v, null, 2);
  return s && s.length > n ? `${s.slice(0, n)}… (${s.length} chars)` : s;
}

// ── Harness ─────────────────────────────────────────────────────────────

class Harness {
  constructor(binary, componentPath, scenario) {
    this.binary = path.resolve(binary);
    this.componentPath = path.resolve(componentPath);
    this.scenario = scenario;
    this.dir = path.join(
      REPO,
      ".scratch",
      "plugin-smoke",
      `${Date.now()}-${randomBytes(4).toString("hex")}`,
    );
    this.child = null;
    this.childExited = null;
    this.registry = null;
    this.sink = [];
    this.vars = {};
    this.failed = false;
    this.rpcId = 0;
  }

  report(ok, name, detail) {
    console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
    if (!ok) {
      this.failed = true;
      if (detail) console.log(detail.replace(/^/gm, "      "));
    }
    return ok;
  }

  // ── Local registry + webhook sink ──

  async startRegistry(manifest, wasm) {
    const sha256 = createHash("sha256").update(wasm).digest("hex");
    const server = http.createServer((req, res) => {
      const chunks = [];
      req.on("data", (c) => chunks.push(c));
      req.on("end", () => {
        const url = new URL(req.url, "http://x");
        if (url.pathname.startsWith("/sink")) {
          const raw = Buffer.concat(chunks).toString("utf8");
          let body = raw;
          try {
            body = JSON.parse(raw);
          } catch {}
          this.sink.push({
            method: req.method,
            path: url.pathname,
            headers: req.headers,
            body,
          });
          res.writeHead(200, { "content-type": "application/json" });
          return res.end("{}");
        }
        if (req.method === "GET" && url.pathname === "/registry-v2.json") {
          const caps = manifest.capabilities ?? [];
          const doc = {
            schema_version: 2,
            plugins: [
              {
                id: manifest.id,
                name: manifest.name ?? manifest.id,
                description: manifest.description ?? "",
                author: "smoke",
                version: manifest.version,
                url: `${this.vars.REGISTRY}/${manifest.id}.wasm`,
                sha256,
                min_peckboard: null,
                // v2 key (the server reads it as an alias of v1 `permissions`;
                // sending both is a duplicate-field error).
                capabilities: caps,
                hooks: manifest.hooks ?? [],
              },
            ],
            mcp_servers: [],
          };
          res.writeHead(200, { "content-type": "application/json" });
          return res.end(JSON.stringify(doc));
        }
        if (req.method === "GET" && url.pathname === `/${manifest.id}.wasm`) {
          res.writeHead(200, { "content-type": "application/wasm" });
          return res.end(wasm);
        }
        res.writeHead(404);
        res.end();
      });
    });
    await new Promise((resolve, reject) => {
      server.once("error", reject);
      server.listen(0, "127.0.0.1", resolve);
    });
    this.registry = server;
    this.vars.REGISTRY = `http://127.0.0.1:${server.address().port}`;
    this.vars.SINK = `${this.vars.REGISTRY}/sink`;
  }

  // ── Server process ──

  async startServer() {
    const port = await pickPortPair();
    const dataDir = path.join(this.dir, "data");
    fs.mkdirSync(dataDir, { recursive: true });
    this.logPath = path.join(this.dir, "server.log");
    const log = fs.openSync(this.logPath, "a");
    this.password = randomBytes(18).toString("base64url").slice(0, 24);
    this.child = spawn(
      this.binary,
      [
        "--data-dir",
        dataDir,
        "--port",
        String(port),
        "--https-port",
        String(port + 1),
        "--host",
        "127.0.0.1",
      ],
      {
        cwd: this.dir,
        stdio: ["ignore", log, log],
        env: {
          ...process.env,
          PECKBOARD_NO_RESUME: "1",
          PECKBOARD_BOOTSTRAP_USERNAME: "smoke-admin",
          PECKBOARD_BOOTSTRAP_PASSWORD: this.password,
          PECKBOARD_TTS_DOWNLOAD: "0",
          PECKBOARD_CLAUDE_MODEL_DISCOVERY: "0",
          PECKBOARD_PLUGIN_REGISTRY_URL: `${this.vars.REGISTRY}/registry-v2.json`,
        },
      },
    );
    fs.closeSync(log);
    this.childExited = new Promise((resolve) => {
      this.child.once("exit", (code, signal) => resolve({ code, signal }));
      this.child.once("error", (err) => resolve({ error: err }));
    });
    this.vars.BASE = `http://127.0.0.1:${port}`;
    console.log(`server pid ${this.child.pid} on ${this.vars.BASE}`);
  }

  /** Stop only the child we started: SIGTERM, SIGKILL after 5 s. */
  async stopServer() {
    const child = this.child;
    if (!child || child.exitCode !== null || child.signalCode !== null) return;
    if (process.platform === "win32") {
      child.kill();
    } else {
      child.kill("SIGTERM");
    }
    const done = await Promise.race([
      this.childExited.then(() => true),
      sleep(5000).then(() => false),
    ]);
    if (!done) {
      child.kill("SIGKILL");
      await Promise.race([this.childExited, sleep(2000)]);
    }
  }

  serverLogTail(n = 40) {
    try {
      const lines = fs.readFileSync(this.logPath, "utf8").split(/\r?\n/);
      return lines.slice(-n - 1).join("\n");
    } catch {
      return "(no server.log)";
    }
  }

  // ── HTTP ──

  async request(method, p, { body, auth = true, headers = {} } = {}) {
    const h = { ...headers };
    if (auth && this.token) h.authorization = `Bearer ${this.token}`;
    let payload;
    if (body !== undefined) {
      h["content-type"] ??= "application/json";
      payload = typeof body === "string" ? body : JSON.stringify(body);
    }
    const res = await fetch(`${this.vars.BASE}${p}`, {
      method,
      headers: h,
      body: payload,
      redirect: "manual",
      signal: AbortSignal.timeout(30000),
    });
    const text = await res.text();
    let parsed = text;
    try {
      parsed = text ? JSON.parse(text) : null;
    } catch {}
    return {
      status: res.status,
      headers: Object.fromEntries(
        [...res.headers].map(([k, v]) => [k.toLowerCase(), v]),
      ),
      body: parsed,
    };
  }

  /** Call `fn`; report FAIL and throw when it throws or returns a message. */
  async setup(name, fn) {
    let err;
    try {
      err = await fn();
    } catch (e) {
      err = e?.stack ?? String(e);
    }
    this.report(!err, name, err || undefined);
    if (err) throw new Error(`setup step '${name}' failed`);
  }

  expectStatus(res, ok, what) {
    if (ok(res.status)) return null;
    return `${what}: HTTP ${res.status}\n${trunc(res.body)}`;
  }

  async waitHealthy() {
    const deadline = Date.now() + 60000;
    while (Date.now() < deadline) {
      if (this.child.exitCode !== null || this.child.signalCode !== null) {
        return `server exited early (code ${this.child.exitCode}, signal ${this.child.signalCode})`;
      }
      try {
        const r = await this.request("GET", "/api/health", { auth: false });
        if (r.status === 200) return null;
      } catch {}
      await sleep(250);
    }
    return "server not healthy after 60 s";
  }

  // ── Scenario setup ──

  async bootstrap(manifest) {
    const sc = this.scenario;
    await this.setup("server healthy", () => this.waitHealthy());
    await this.setup("login", async () => {
      const r = await this.request("POST", "/api/auth/login", {
        auth: false,
        body: { username: "smoke-admin", password: this.password },
      });
      if (r.status !== 200 || !r.body?.token) {
        return this.expectStatus(r, () => false, "POST /api/auth/login");
      }
      this.token = r.body.token;
      const s = await this.request("POST", "/api/settings/setup/complete");
      return this.expectStatus(
        s,
        (c) => c >= 200 && c < 300,
        "POST /api/settings/setup/complete",
      );
    });

    // MCP auth. `/mcp` accepts a per-dispatch agent token (only minted for a
    // running agent) or an OAuth client_credentials access token. An admin
    // mints a client bound to a folder (POST /api/oauth-clients
    // {name, folder_id} → {client: {client_id, session_id}, client_secret}),
    // then swaps the secret at POST /oauth/token for a 1-hour `pbat_` bearer.
    // Both are served over loopback HTTP. The client's backing session is
    // sealed (`external_mcp`): plugin tools are callable, except the
    // agent-driving names in `external_blocked_tool_names()`.
    await this.setup("oauth client", async () => {
      const work = path.join(this.dir, "work");
      fs.mkdirSync(work, { recursive: true });
      this.vars.WORK_DIR = work;
      const f = await this.request("POST", "/api/folders", {
        body: { name: "plugin-smoke", path: work, create: true },
      });
      if (f.status !== 201) {
        return this.expectStatus(f, () => false, "POST /api/folders");
      }
      this.vars.FOLDER_ID = f.body.id;
      const c = await this.request("POST", "/api/oauth-clients", {
        body: { name: "plugin-smoke", folder_id: f.body.id },
      });
      if (c.status !== 201) {
        return this.expectStatus(c, () => false, "POST /api/oauth-clients");
      }
      this.vars.SESSION_ID = c.body.client.session_id;
      const t = await this.request("POST", "/oauth/token", {
        auth: false,
        body: {
          grant_type: "client_credentials",
          client_id: c.body.client.client_id,
          client_secret: c.body.client_secret,
        },
      });
      if (t.status !== 200 || !t.body?.access_token) {
        return this.expectStatus(t, () => false, "POST /oauth/token");
      }
      this.mcpToken = t.body.access_token;
      return null;
    });

    const id = manifest.id;
    if (sc.embedded) {
      await this.setup(`activate embedded ${id}`, async () => {
        const r = await this.request("POST", "/api/plugins/registry/install", {
          body: { id },
        });
        if (r.status === 200 && r.body?.status === "approved") return null;
        return `POST /api/plugins/registry/install: HTTP ${r.status}, want status "approved"\n${trunc(r.body)}`;
      });
    } else {
      await this.setup(`install ${id}`, async () => {
        const r = await this.request("POST", "/api/plugins/registry/install", {
          body: { id },
        });
        if (r.status === 200 && r.body?.plugin?.status === "pending") {
          return null;
        }
        return `POST /api/plugins/registry/install: HTTP ${r.status}, want plugin.status "pending"\n${trunc(r.body)}`;
      });
      await this.setup(`grant ${id}`, async () => {
        const body = { decision: "grant" };
        if (sc.grant) body.grant = substitute(sc.grant, this.vars);
        const r = await this.request(
          "POST",
          `/api/plugins/${encodeURIComponent(id)}/grants`,
          { body },
        );
        if (r.status === 200 && r.body?.plugin?.status === "approved") {
          return null;
        }
        return `POST /api/plugins/${id}/grants: HTTP ${r.status}, want plugin.status "approved"\n${trunc(r.body)}`;
      });
    }
    if (sc.settings) {
      await this.setup(`settings ${id}`, async () => {
        const r = await this.request(
          "PUT",
          `/api/plugins/${encodeURIComponent(id)}/settings`,
          { body: { updates: substitute(sc.settings, this.vars) } },
        );
        return this.expectStatus(
          r,
          (c) => c === 200,
          `PUT /api/plugins/${id}/settings`,
        );
      });
    }
  }

  // ── Steps ──

  async mcp(spec) {
    const method = spec.method ?? "tools/call";
    const params =
      method === "tools/call"
        ? { name: spec.tool, arguments: spec.arguments ?? {} }
        : (spec.params ?? {});
    const res = await fetch(`${this.vars.BASE}/mcp`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${this.mcpToken}`,
      },
      body: JSON.stringify({
        jsonrpc: "2.0",
        id: ++this.rpcId,
        method,
        params,
      }),
      signal: AbortSignal.timeout(60000),
    });
    const text = await res.text();
    let rpc;
    try {
      rpc = JSON.parse(text);
    } catch {
      return { error: { http: res.status, body: text } };
    }
    if (rpc.error) return { error: rpc.error };
    const result = rpc.result ?? null;
    if (result?.isError) return { error: result };
    const first = result?.content?.[0]?.text;
    if (typeof first === "string") {
      try {
        result.json = JSON.parse(first);
      } catch {}
    }
    return { result };
  }

  /** One `mcp` or `http` call of a `parallel` step: {ok, actual}. */
  async oneCall(spec) {
    if (spec.mcp) {
      const { result, error } = await this.mcp(spec.mcp);
      return error
        ? { ok: false, actual: error }
        : { ok: true, actual: result };
    }
    if (spec.http) {
      const h = spec.http;
      const actual = await this.request(h.method ?? "GET", h.path, {
        body: h.body,
        auth: h.auth !== false,
        headers: h.headers,
      });
      return { ok: actual.status >= 200 && actual.status < 300, actual };
    }
    throw new Error("a parallel call needs mcp or http");
  }

  async runParallel(spec) {
    const calls = spec.calls ?? [];
    if (!calls.length) throw new Error("parallel step without calls");
    const repeat = spec.repeat ?? 1;
    const minOk = spec.min_ok ?? 0;
    const minError = spec.min_error ?? 0;
    const totals = { bursts: 0, ok: 0, error: 0, last: [] };
    for (let burst = 0; burst < repeat; burst++) {
      const results = await Promise.all(calls.map((c) => this.oneCall(c)));
      totals.bursts++;
      totals.last = results;
      const problems = [];
      let ok = 0;
      let error = 0;
      results.forEach((r, i) => {
        if (r.ok) {
          ok++;
          if (spec.ok) {
            for (const p of mismatches(spec.ok, r.actual, `$.last[${i}]`)) {
              problems.push(p);
            }
          }
        } else {
          error++;
          if (!spec.error) problems.push(`$.last[${i}]: unexpected error`);
          else {
            for (const p of mismatches(spec.error, r.actual, `$.last[${i}]`)) {
              problems.push(p);
            }
          }
        }
      });
      totals.ok += ok;
      totals.error += error;
      if (problems.length) return { actual: totals, problems };
      if (ok >= minOk && error >= minError) return { actual: totals, problems };
    }
    return {
      actual: totals,
      problems: [
        `no burst of ${totals.bursts} had >= ${minOk} ok and >= ${minError} failed calls`,
      ],
    };
  }

  async runStep(raw) {
    const step = substitute(raw, this.vars);
    const name = step.name ?? JSON.stringify(step).slice(0, 60);
    let actual;
    let problems = [];
    try {
      if (step.mcp || step.http) {
        const until = step.until
          ? { timeout_ms: 10000, ...(step.until === true ? {} : step.until) }
          : null;
        const deadline = until ? Date.now() + until.timeout_ms : 0;
        for (;;) {
          problems = [];
          if (step.mcp) {
            const { result, error } = await this.mcp(step.mcp);
            if (step.expect_error) {
              if (!error) {
                problems.push("expected an MCP error, got a result");
                actual = result;
              } else actual = error;
            } else if (error) {
              problems.push("unexpected MCP error");
              actual = error;
            } else actual = result;
            if (!problems.length && step.expect) {
              problems = mismatches(step.expect, actual);
            }
          } else {
            const h = step.http;
            actual = await this.request(h.method ?? "GET", h.path, {
              body: h.body,
              auth: h.auth !== false,
              headers: h.headers,
            });
            if (step.expect) problems = mismatches(step.expect, actual);
          }
          if (!until || !problems.length || Date.now() >= deadline) break;
          await sleep(250);
        }
      } else if (step.audit || step.sink || step.fixture) {
        const spec = step.audit ?? step.sink ?? step.fixture;
        const timeout = spec.timeout_ms ?? (step.audit ? 5000 : 10000);
        const deadline = Date.now() + timeout;
        const id = spec.plugin ?? this.scenario.plugin;
        for (;;) {
          if (step.audit) {
            const r = await this.request(
              "GET",
              `/api/plugins/${encodeURIComponent(id)}/audit?limit=200`,
            );
            actual = r.status === 200 ? r.body?.entries : r;
          } else if (step.fixture) {
            if (!this.fixture) throw new Error("scenario has no fixture");
            actual = this.fixture.requests;
          } else {
            actual = this.sink;
          }
          problems = spec.expect ? mismatches(spec.expect, actual) : [];
          if (!problems.length || Date.now() >= deadline) break;
          await sleep(250);
        }
        if (step.audit && !Array.isArray(actual)) {
          problems.unshift("audit route did not answer 200 with `entries`");
        }
      } else if (step.parallel) {
        ({ actual, problems } = await this.runParallel(step.parallel));
        if (!problems.length && step.expect) {
          problems = mismatches(step.expect, actual);
        }
      } else {
        problems.push(
          "step has none of mcp / http / audit / sink / fixture / parallel",
        );
      }
    } catch (e) {
      problems.push(String(e?.stack ?? e));
    }
    if (!problems.length && step.save) {
      for (const [k, p] of Object.entries(step.save)) {
        const v = pick(actual, p);
        if (v === undefined) problems.push(`save ${k}: nothing at ${p}`);
        else this.vars[k] = v;
      }
    }
    const expected =
      step.audit?.expect ??
      step.sink?.expect ??
      step.fixture?.expect ??
      step.expect;
    this.report(
      !problems.length,
      name,
      problems.length
        ? [
            ...problems.slice(0, 10),
            `expected: ${trunc(expected ?? (step.expect_error ? "an error" : "success"))}`,
            `actual:   ${trunc(actual)}`,
          ].join("\n")
        : undefined,
    );
  }

  async run() {
    fs.mkdirSync(this.dir, { recursive: true });
    console.log(`scratch: ${path.relative(REPO, this.dir)}`);
    const wasm = fs.readFileSync(this.componentPath);
    let manifest;
    await this.setup("read manifest", () => {
      manifest = readManifest(wasm);
      if (manifest.id !== this.scenario.plugin) {
        return `component id '${manifest.id}' != scenario plugin '${this.scenario.plugin}'`;
      }
      this.vars.PLUGIN = manifest.id;
      return null;
    });
    await this.startRegistry(manifest, wasm);
    if (this.scenario.fixture) {
      await this.setup("fixture server", async () => {
        const mod = await import(
          pathToFileURL(path.resolve(REPO, this.scenario.fixture)).href
        );
        this.fixture = await mod.start();
        this.vars.FIXTURE = this.fixture.url;
        Object.assign(this.vars, this.fixture.vars ?? {});
        return null;
      });
    }
    await this.startServer();
    await this.bootstrap(manifest);
    for (const step of this.scenario.steps ?? []) await this.runStep(step);
  }

  async cleanup() {
    await this.stopServer();
    if (this.fixture) await this.fixture.close();
    if (this.registry) {
      this.registry.closeAllConnections?.();
      await new Promise((r) => this.registry.close(() => r()));
    }
    if (this.failed) {
      console.log(`--- last 40 lines of ${this.logPath ?? "server.log"} ---`);
      console.log(this.serverLogTail(40));
    }
    if (process.env.PLUGIN_SMOKE_KEEP === "1") {
      console.log(`kept ${this.dir}`);
    } else {
      fs.rmSync(this.dir, { recursive: true, force: true, maxRetries: 5 });
    }
  }
}

async function main(argv) {
  if (argv.length !== 3) {
    console.error(
      "usage: node scripts/plugin-smoke.mjs <binary> <component.wasm> <scenario.json>",
    );
    return 2;
  }
  const [binary, component, scenarioPath] = argv;
  const scenario = JSON.parse(fs.readFileSync(scenarioPath, "utf8"));
  const h = new Harness(binary, component, scenario);
  let stopping = false;
  const onSignal = (sig) => {
    if (stopping) return;
    stopping = true;
    console.log(`\n${sig}: stopping server pid ${h.child?.pid ?? "-"}`);
    h.failed = true;
    h.cleanup().finally(() => process.exit(130));
  };
  process.on("SIGINT", onSignal);
  process.on("SIGTERM", onSignal);
  // Last resort if the event loop dies with the server still up.
  process.on("exit", () => {
    if (h.child && h.child.exitCode === null && h.child.signalCode === null) {
      try {
        h.child.kill(process.platform === "win32" ? undefined : "SIGKILL");
      } catch {}
    }
  });
  try {
    await h.run();
  } catch (e) {
    h.failed = true;
    if (!String(e?.message).startsWith("setup step")) {
      console.log(`FAIL  harness: ${e?.stack ?? e}`);
    }
  }
  await h.cleanup();
  console.log(h.failed ? "plugin smoke: FAILED" : "plugin smoke: ok");
  return h.failed ? 1 : 0;
}

if (
  process.argv[1] &&
  path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)
) {
  main(process.argv.slice(2)).then((code) => process.exit(code));
}

// Globals for the QuickJS backend. `peck-plugin-build` generates a prelude
// module that the plugin entry imports first; it calls
// `installQuickjsGlobals` with the host's `wasi:random/random`
// `get-random-bytes`, so these globals exist before any plugin module runs:
//
// - `console`: the SDK shim (`console.js`) as a real property of
//   `globalThis`, so library code that reads it from `globalThis` finds it.
//   The bundle-time inject of the same module stays (it keeps jco from
//   importing `jco:node/console`).
// - `URL`, `URLSearchParams`: the SDK shims (`url.js`,
//   `url-search-params.js`), passed in by the prelude only when the plugin's
//   bundle names them (`peck-plugin-build` checks the bundle's syntax tree:
//   an identifier or a property `URL` / `URLSearchParams`, so
//   `globalThis.URL` counts). `URL` carries the IDNA tables and costs about
//   4 MB of component, so a plugin that never names them does not pay for
//   them.
// - `crypto.getRandomValues`, `crypto.randomUUID` (RFC 4122 version 4):
//   bytes from the host, read per call.
// - `Math.random`: xoshiro128** seeded from 16 host bytes per instance.
//
// The module graph is evaluated at build time (Wizer snapshot), so every
// instance starts from the same memory image. Randomness read then would be
// replayed in every instance: before `live()` (the generated `setup` export
// calls it first) `crypto` throws, and `Math.random` is the engine's own
// generator, whose sequence is baked into the snapshot. `live()` seeds
// `Math.random` from the host.
import console from "./console.js";

const MAX_BYTES = 65536;

const INTEGER_ARRAYS = [
  "Int8Array",
  "Uint8Array",
  "Uint8ClampedArray",
  "Int16Array",
  "Uint16Array",
  "Int32Array",
  "Uint32Array",
  "BigInt64Array",
  "BigUint64Array",
];

function isIntegerArray(v) {
  if (!ArrayBuffer.isView(v) || v instanceof DataView) return false;
  const tag = Object.prototype.toString.call(v).slice(8, -1);
  return INTEGER_ARRAYS.includes(tag);
}

function quotaError(n) {
  const e = new Error(
    `crypto.getRandomValues: ${n} bytes requested, at most ${MAX_BYTES} allowed`,
  );
  e.name = "QuotaExceededError";
  return e;
}

const HEX = Array.from({ length: 256 }, (_, i) =>
  i.toString(16).padStart(2, "0"),
);

/**
 * RFC 4122 version 4 UUID text from 16 random bytes (modified in place).
 * @param {Uint8Array} b
 */
export function uuidV4(b) {
  b[6] = (b[6] & 0x0f) | 0x40;
  b[8] = (b[8] & 0x3f) | 0x80;
  let s = "";
  for (let i = 0; i < 16; i++) {
    if (i === 4 || i === 6 || i === 8 || i === 10) s += "-";
    s += HEX[b[i]];
  }
  return s;
}

/**
 * xoshiro128** over four 32-bit words; returns doubles in [0, 1) with 53
 * random bits.
 * @param {Uint8Array} seed 16 bytes
 */
export function xoshiro128(seed) {
  const w = new Uint32Array(4);
  for (let i = 0; i < 4; i++)
    w[i] =
      seed[4 * i] |
      (seed[4 * i + 1] << 8) |
      (seed[4 * i + 2] << 16) |
      (seed[4 * i + 3] << 24);
  // The all-zero state is the generator's only fixed point.
  if ((w[0] | w[1] | w[2] | w[3]) === 0) w[0] = 0x9e3779b9;
  let [a, b, c, d] = w;
  const next = () => {
    const t = b << 9;
    let r = Math.imul(b, 5);
    r = Math.imul((r << 7) | (r >>> 25), 9);
    c ^= a;
    d ^= b;
    b ^= c;
    a ^= d;
    c ^= t;
    d = (d << 11) | (d >>> 21);
    return r >>> 0;
  };
  return () => ((next() >>> 5) * 67108864 + (next() >>> 6)) / 9007199254740992;
}

/**
 * Install the QuickJS globals on `target`.
 * @param {(n: number) => Uint8Array | number[]} getRandomBytes host random
 *   bytes (`wasi:random/random` `get-random-bytes`)
 * @param {object} [target] the global object (tests pass their own)
 * @param {Record<string, unknown>} [shims] further globals to define, by
 *   name (the prelude passes `URL` / `URLSearchParams` when the bundle names
 *   them)
 * @returns {{ live(): void }} `live()` marks the instance as running (not
 *   snapshotting) and seeds `Math.random`; called by the generated `setup`
 */
export function installQuickjsGlobals(
  getRandomBytes,
  target = globalThis,
  shims = {},
) {
  let isLive = false;

  const hostBytes = (n) => {
    const got = getRandomBytes(n);
    if (!got || got.length !== n)
      throw new Error(`host returned ${got?.length} random bytes, wanted ${n}`);
    return got;
  };

  const requireLive = (what) => {
    if (!isLive)
      throw new Error(
        `${what} is not available while plugin modules initialise (that code runs once at build time and its result would repeat in every instance); call it from setup or handle`,
      );
  };

  const crypto = {
    getRandomValues(array) {
      if (!isIntegerArray(array))
        throw new TypeError(
          "crypto.getRandomValues: argument must be an integer TypedArray",
        );
      if (array.byteLength > MAX_BYTES) throw quotaError(array.byteLength);
      requireLive("crypto.getRandomValues");
      if (array.byteLength > 0)
        new Uint8Array(array.buffer, array.byteOffset, array.byteLength).set(
          hostBytes(array.byteLength),
        );
      return array;
    },
    randomUUID() {
      requireLive("crypto.randomUUID");
      return uuidV4(Uint8Array.from(hostBytes(16)));
    },
  };

  const define = (name, value) =>
    Object.defineProperty(target, name, {
      value,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  define("console", console);
  for (const [name, value] of Object.entries(shims)) define(name, value);
  define("crypto", crypto);

  return {
    live() {
      if (isLive) return;
      target.Math.random = xoshiro128(Uint8Array.from(hostBytes(16)));
      isLive = true;
    },
  };
}

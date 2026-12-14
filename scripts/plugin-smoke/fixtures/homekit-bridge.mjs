// Smoke fixture for the homekit plugin: a fake homekit-bridge (BRIDGE_API.md
// subset: health, devices, characteristics, identify, discover, Hue
// listings) on loopback, and a scratch home directory holding the bridge's
// token file at ~/.config/homekit-bridge/token.
//
// The server inherits the harness's environment and the fixture starts
// first, so `start()` points HOME at the scratch home: the plugin's granted
// path `~/.config/homekit-bridge` then resolves there and never reads a real
// token on the build box. `close()` restores HOME and removes the directory.
//
// Vars: HK_SETTING_TOKEN (for the `bridge_token` setting), HK_FILE_TOKEN (in
// the token file), HK_HOME. The bridge accepts either token and answers 401
// to anything else.

import fs from "node:fs";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { fileURLToPath } from "node:url";
import { startFixture } from "./http-fixture.mjs";

const REPO = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "../../..",
);

const ch = (iid, type, format, perms, value, extra = {}) => ({
  iid,
  type,
  format,
  perms,
  unit: null,
  min: null,
  max: null,
  step: null,
  valid_values: null,
  value,
  ...extra,
});
const RW = ["pr", "pw", "ev"];

function lamp() {
  return {
    id: "AA:BB:CC:00:00:01",
    name: "Desk lamp",
    accessory_name: "Bulb 0001",
    manufacturer: "Nanoleaf",
    model: "Essentials A19",
    category: 5,
    category_name: "lightbulb",
    address: "192.168.1.41",
    port: 5001,
    connected: true,
    last_seen: new Date().toISOString(),
    firmware: "1.0.0",
    source: "homekit",
    room: null,
    room_id: null,
    accessories: [
      {
        aid: 1,
        name: "Bulb 0001",
        services: [
          {
            iid: 1,
            type: "accessory-information",
            name: "Accessory Information",
            characteristics: [
              ch(2, "identify", "bool", ["pw"], null),
              ch(3, "name", "string", ["pr"], "Bulb 0001"),
            ],
          },
          {
            iid: 9,
            type: "lightbulb",
            name: "Light",
            primary: true,
            characteristics: [
              ch(10, "on", "bool", RW, true),
              ch(11, "brightness", "int", RW, 60, {
                unit: "percentage",
                min: 0,
                max: 100,
                step: 1,
              }),
            ],
          },
        ],
      },
    ],
  };
}

export async function start() {
  const home = path.join(
    REPO,
    ".scratch",
    "plugin-smoke-fixtures",
    `homekit-${Date.now()}-${randomBytes(3).toString("hex")}`,
    "home",
  );
  const settingToken = `setting-${randomBytes(12).toString("hex")}`;
  const fileToken = `file-${randomBytes(12).toString("hex")}`;
  fs.mkdirSync(path.join(home, ".config", "homekit-bridge"), {
    recursive: true,
  });
  fs.writeFileSync(
    path.join(home, ".config", "homekit-bridge", "token"),
    fileToken + "\n",
    { mode: 0o600 },
  );
  const previousHome = process.env.HOME;
  process.env.HOME = home;

  const device = lamp();
  const fx = await startFixture((req) => {
    const auth = req.headers.authorization ?? "";
    if (auth !== `Bearer ${settingToken}` && auth !== `Bearer ${fileToken}`) {
      return {
        status: 401,
        body: { error: "unauthorized", code: "unauthorized" },
      };
    }
    const p = req.path;
    if (req.method === "GET" && p === "/health") {
      return {
        body: {
          ok: true,
          version: "0.2.0",
          paired: 1,
          connected: 1,
          hue_bridges: 0,
          hue_linked: 0,
        },
      };
    }
    if (req.method === "GET" && p === "/devices") {
      return { body: { devices: [device] } };
    }
    const m = /^\/devices\/([^/]+)(\/[a-z]+)?$/.exec(p);
    if (m && decodeURIComponent(m[1]) === device.id) {
      if (req.method === "GET" && !m[2]) return { body: device };
      if (req.method === "POST" && m[2] === "/characteristics") {
        for (const s of req.body?.set ?? []) {
          for (const svc of device.accessories[0].services) {
            for (const c of svc.characteristics) {
              if (c.iid === s.iid) c.value = s.value;
            }
          }
        }
        return { body: { device } };
      }
      if (req.method === "POST" && m[2] === "/identify") {
        return { body: { ok: true } };
      }
    }
    if (req.method === "GET" && p === "/discover") {
      return {
        body: {
          accessories: [
            {
              id: "AA:BB:CC:00:00:09",
              name: "Plug 0009",
              category_name: "outlet",
              address: "192.168.1.49",
              port: 5009,
              paired: false,
              status: "available",
            },
          ],
        },
      };
    }
    if (req.method === "GET" && p === "/hue/bridges") {
      return { body: { bridges: [] } };
    }
    if (req.method === "GET" && p === "/hue/groups") {
      return { body: { groups: [] } };
    }
    if (req.method === "GET" && p === "/hue/scenes") {
      return { body: { scenes: [] } };
    }
    return { status: 404, body: { error: "not found", code: "not_found" } };
  });

  return {
    url: fx.url,
    requests: fx.requests,
    vars: {
      HK_SETTING_TOKEN: settingToken,
      HK_FILE_TOKEN: fileToken,
      HK_HOME: home,
    },
    close: async () => {
      await fx.close();
      if (previousHome === undefined) delete process.env.HOME;
      else process.env.HOME = previousHome;
      fs.rmSync(path.dirname(home), { recursive: true, force: true });
    },
  };
}

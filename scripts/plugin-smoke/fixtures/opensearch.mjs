// Fixture for scripts/plugin-smoke/opensearch.json: a tiny in-memory
// OpenSearch REST API with basic auth (admin / smoke-password): `GET /`,
// `_cluster/health`, `_cat/indices`, document index / get / delete and a
// `_search` that returns every stored document of the index.

import { startFixture } from "./http-fixture.mjs";

const AUTH = `Basic ${Buffer.from("admin:smoke-password").toString("base64")}`;

export function start() {
  const indices = new Map(); // index -> Map(id -> source)
  let nextId = 1;
  return startFixture((req) => {
    if (req.headers.authorization !== AUTH) {
      return {
        status: 401,
        headers: { "www-authenticate": 'Basic realm="OpenSearch Security"' },
        body: "Unauthorized",
      };
    }
    const parts = req.path.split("/").filter(Boolean).map(decodeURIComponent);
    const docs = (index) => {
      if (!indices.has(index)) indices.set(index, new Map());
      return indices.get(index);
    };
    if (req.method === "GET" && parts.length === 0) {
      return {
        body: {
          cluster_name: "smoke-cluster",
          version: { distribution: "opensearch", number: "2.19.0" },
        },
      };
    }
    if (req.method === "GET" && req.path === "/_cluster/health") {
      return {
        body: {
          status: "green",
          number_of_nodes: 1,
          active_shards: indices.size,
          relocating_shards: 0,
          initializing_shards: 0,
          unassigned_shards: 0,
        },
      };
    }
    if (req.method === "GET" && req.path === "/_cat/indices") {
      return {
        body: [...indices].map(([index, d]) => ({
          health: "green",
          status: "open",
          index,
          "docs.count": String(d.size),
          pri: "1",
          rep: "0",
          "store.size": "1kb",
        })),
      };
    }
    const [index, op, id] = parts;
    if (op === "_doc") {
      const d = docs(index);
      if (req.method === "PUT" || req.method === "POST") {
        const key = id ?? `auto-${nextId++}`;
        const created = !d.has(key);
        d.set(key, req.body);
        return {
          status: created ? 201 : 200,
          body: {
            _index: index,
            _id: key,
            result: created ? "created" : "updated",
            _version: 1,
          },
        };
      }
      if (req.method === "GET") {
        return d.has(id)
          ? {
              body: {
                _index: index,
                _id: id,
                _version: 1,
                found: true,
                _source: d.get(id),
              },
            }
          : { status: 404, body: { _index: index, _id: id, found: false } };
      }
      if (req.method === "DELETE") {
        const had = d.delete(id);
        return {
          status: had ? 200 : 404,
          body: {
            _index: index,
            _id: id,
            result: had ? "deleted" : "not_found",
            _version: 2,
          },
        };
      }
    }
    if (op === "_search" && (req.method === "POST" || req.method === "GET")) {
      if (!indices.has(index)) {
        return {
          status: 404,
          body: {
            error: {
              type: "index_not_found_exception",
              reason: `no such index [${index}]`,
            },
            status: 404,
          },
        };
      }
      const hits = [...indices.get(index)].map(([hid, src]) => ({
        _index: index,
        _id: hid,
        _score: 1.0,
        _source: src,
      }));
      return {
        body: {
          took: 1,
          timed_out: false,
          hits: { total: { value: hits.length, relation: "eq" }, hits },
        },
      };
    }
    return {
      status: 400,
      body: {
        error: {
          type: "illegal_argument_exception",
          reason: `fixture has no ${req.method} ${req.path}`,
        },
      },
    };
  });
}

---
title: OpenSearch
parent: Plugins
nav_order: 20
---

# OpenSearch

The OpenSearch plugin lets sessions query and manage an OpenSearch cluster — or any Elasticsearch-compatible cluster — over its REST API directly, with no separate MCP server process to run. Set the cluster URL (`base_url`), `username`, and `password` (stored as a secret) in the plugin's settings form, Settings → Plugins → OpenSearch. Sessions cannot change them, and `config.json` is no longer read.

| Tool                    | What it does                                                         |
| ----------------------- | -------------------------------------------------------------------- |
| `opensearch_configure`  | Changes nothing; answers that the connection is set in Settings      |
| `opensearch_status`     | Pings the cluster and reports name, version, and health              |
| `opensearch_indices`    | Lists indices with health, doc counts, shards, and disk size         |
| `opensearch_search`     | Searches an index with query DSL or a Lucene `q` string              |
| `opensearch_get_doc`    | Fetches one document by id                                           |
| `opensearch_index_doc`  | Stores a JSON document, creating the index if needed                 |
| `opensearch_delete_doc` | Deletes one document by id                                           |
| `opensearch_request`    | Escape hatch: any REST endpoint — mappings, `_bulk`, `_cat`, reindex |

<details markdown="1">
<summary>Capabilities, and a naming note</summary>

Hooks: `mcp.tool.invoke`. At install it asks for its own settings, the `password` secret, and outbound HTTP to the `base_url` origin only, including LAN and loopback addresses — which reaching a self-hosted cluster requires. The password is optional: if you do not grant the secret, the plugin logs a warning and connects with an empty password. A call the grant does not cover is refused and shows in the plugin's audit log.

The registry also carries a separate community **OpenSearch MCP server** entry (the OpenSearch Project's `opensearch-mcp-server-py`, run via `uvx` with `OPENSEARCH_URL` and credential environment variables) in the [MCP Server Catalog]({{ "/mcp-servers.html" | relative_url }}). Same name, different thing: this page describes the first-party WebAssembly plugin, which needs no Python runtime.

</details>

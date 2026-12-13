# Port Notes: `opensearch`

Card B1. Repository `.wt-plugin-runtime/peck-plugins/opensearch`, branch `component-port`, base `72dd6c4` (`PORT-BASES.md`), port commit `488ac9e`. Version 0.1.0 → 1.0.0. Rust, `wasm32-wasip2`, SDK tag `plugin-sdk-v1.0.0-rc.2` (no SDK fix).

## Manifest

| Field                     | Value                                                                           | Why                                                                                                                                                                  |
| ------------------------- | ------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`            | `settings`, `secrets`, `http`                                                   | Inventory §3.3: `http_request`, `get_plugin_setting` (+ `set_plugin_setting`, now gone)                                                                              |
| `secrets`                 | `password`                                                                      | The only `secret: true` setting; `username` is a plain setting                                                                                                       |
| `network.origin_settings` | `base_url`                                                                      | Inventory §3.5: only the configured cluster. `opensearch_request` keeps its in-cluster path check, and the host now enforces the origin as well                      |
| `network.lan`, `loopback` | `true`                                                                          | Inventory §3.5 "self-hosted, LAN allowed"; the README's dev cluster is `http://localhost:9200`. Only the `base_url` origin is reachable; an operator may untick them |
| `deadline_secs`           | 90                                                                              | Old `call_timeout_secs` 90 (covers the client's 60 s per-exchange timeout)                                                                                           |
| `concurrency`             | 1                                                                               | Today's value                                                                                                                                                        |
| tools, settings           | eight `opensearch_*` tools; `base_url` (`url`), `username`, `password` (secret) | Names, ids, schemas unchanged except `opensearch_configure` (no arguments now); `required` and tool `title` dropped                                                  |

Imports: `get-plugin-setting`, `http-request`, `log` (always allowed). Nothing beyond the inventory was needed.

## Deviations From Old Behaviour (Release Notes)

- **`opensearch_configure` changes nothing**; it answers "opensearch_configure changes nothing: configure this in Settings. …" without a host call. (`username` alone would have been writable as a `plugin_writable` setting, but a half-working configure tool is worse than a clear answer; all three belong in Settings.) `mask_secret`, only used by the old tool, is removed with its test.
- **`config.json` no longer seeds** `base_url` / `username` / `password`.
- **An ungranted `password` is tolerated.** The password is optional (security-disabled clusters), so if the operator does not grant the secret the plugin logs a warning (`opensearch: setting 'password' could not be read, using none: …`) and connects with the username and an empty password, as for an unset password. Before, a failed setting read failed the call. Unreadable `base_url` / `username` still fail the call.
- Messages that pointed to `opensearch_configure` / `config.json` point to Settings.

## State Audit

No module-level mutable state (no `static`, no `thread_local!`; every call is a stateless REST exchange). `concurrency` stays 1 (today's value); it could be raised without moving state.

## Tests

`cargo test`: 29 (26 before, minus the `mask_secret` test). New: hooks/bad payload; `opensearch_status` through `host::mock` against a fake cluster (basic auth header, ping + health); `opensearch_search` to the index; an ungranted password is logged at `warn` and the request goes out as `admin:`; `opensearch_configure` makes no host call; four `manifest.json` checks (replacing the two old `manifest_json()` tests). Clippy (native and wasm32-wasip2, `-D warnings`) clean.

## Smoke

`scripts/plugin-smoke/opensearch.json` with fixture `scripts/plugin-smoke/fixtures/opensearch.mjs` (in-memory OpenSearch REST API on loopback, basic auth): **ok, 24 steps**. Covers all eight tools (status, index / get / search / indices / raw request / delete, configure → Settings), the fixture seeing basic auth, then two narrowed grants: without the `password` secret the read is denied and audited, the plugin carries on and the cluster answers 401 (`connected: false`, "rejected the credentials"); without `loopback` the request is **denied by the network guard** and audited (`capability: http`).

No core gap found.

## Not Done Here

- `docs/plugins/opensearch.md` still describes configuring through `opensearch_configure`: C2.

## Lines Changed

`git -C peck-plugins/opensearch diff --shortstat 72dd6c4 488ac9e -- . ':(exclude)Cargo.lock'`: 12 files, +626 / −599.

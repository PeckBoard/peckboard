# Port Notes: `nginx-manager`

Card B1. Repository `.wt-plugin-runtime/peck-plugins/nginx-manager`, branch `component-port`, base `67b22b5` (`PORT-BASES.md`), port commit `3f85766`. Version 0.2.0 → 1.0.0. Rust, `wasm32-wasip2`, SDK tag `plugin-sdk-v1.0.0-rc.2` (no SDK fix, no local override needed beyond the standing one).

## Manifest

| Field                     | Value                                            | Why                                                                                                                                                                                                                                              |
| ------------------------- | ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `capabilities`            | `settings`, `secrets`, `http`                    | Reads its settings; reads the secret `api_key`; brokered HTTP (inventory §3.3: `http_request`, `get_plugin_setting`, `set_plugin_setting`; the write is gone, see below). `mcp.tool.invoke` needs no capability                                  |
| `secrets`                 | `api_key`                                        | The only `secret: true` setting                                                                                                                                                                                                                  |
| `network.origin_settings` | `base_url`                                       | Inventory §3.5: the plugin talks only to the configured `base_url`. No host pattern, no wildcard                                                                                                                                                 |
| `network.lan`, `loopback` | `true`                                           | Inventory §3.5 "self-hosted, LAN allowed"; NPM is typically on the LAN (README example `http://192.168.1.10:81`) or the same box. Patterns are checked before addresses, so only the `base_url` origin is reachable. An operator may untick them |
| `deadline_secs`           | 120                                              | Old `call_timeout_secs` 120 (a Let's Encrypt issuance through `npm_call` takes tens of seconds; the client's own `tools/call` timeout is 90 s)                                                                                                   |
| `concurrency`             | 1                                                | Today's value (see state audit)                                                                                                                                                                                                                  |
| `hooks`, `mcp_tools`      | `mcp.tool.invoke`; the same four tool names      | Unchanged names and input schemas, except `npm_configure` (description and an empty schema: it takes no arguments now). Old tool `title` fields dropped (`McpTool` has none)                                                                     |
| `settings`                | `base_url` (`url`), `api_key` (`string`, secret) | Ids, types, descriptions, placeholders unchanged; `key` → `id`, `title` → `label`. `required` dropped: the manifest has no such field (the plugin reports a missing value itself)                                                                |

Nothing was needed that the inventory did not predict. `inspect` shows imports `settings#get-plugin-setting` and `http#http-request` only (`set-plugin-setting` is no longer imported).

## Deviations From Old Behaviour (Release Notes)

- **`npm_configure` changes nothing.** `base_url` is the origin of the network grant and `api_key` is a secret; both are written only through the admin settings API (the host refuses a plugin's write). The tool keeps its name and answers with a cancel: "npm_configure changes nothing: configure this in Settings. …". It makes no host call.
- **`config.json` no longer seeds the settings.** The Extism `init` re-applied `plugins.nginx-manager.config.{base_url,api_key}` on every start. Components get no config; operators set both in Settings → Plugins → nginx-manager. Values already stored stay.
- Error texts that pointed to `npm_configure` or `config.json` now point to Settings.
- Outbound HTTP reaches only the origin in `base_url` (before: any URL the plugin built; in practice the same one).

## State Audit

Module-level mutable state (`src/mcp_client.rs`):

- `SESSION: Mutex<Option<McpSession>>` — the negotiated MCP session (id, protocol version, settings fingerprint). Per instance. With `concurrency` 1 there is one instance; an instance the host discards (missed deadline, re-grant, unload) loses it, and the next call re-initialises (the server's expired-session path already did this). A changed setting changes the fingerprint, so the next call re-initialises; nothing needs the old `invalidate_session` call from `npm_configure`.
- `NEXT_ID: AtomicU64` — JSON-RPC ids; uniqueness only matters within one exchange.

No shared state needs the store; `concurrency` stays 1 (raising it would open one NPM session per instance, which is harmless but not needed).

## Tests

`cargo test`: 23 (14 before). New: dispatch skips other hooks and cancels a bad payload; `npm_status` through `host::mock` against a fake stateful NPM endpoint (Bearer key, session header on later requests, key never echoed); a denied `api_key` read is reported (status) and cancels `npm_call`; `npm_configure` answers with Settings and makes no host call; four `manifest.json` checks (identity, narrowest capabilities, setting ids, every declared tool dispatched). `cargo clippy --all-targets -D warnings` and `--target wasm32-wasip2` clean after fixing one pre-existing `manual_range_contains` in `decode_reply`.

## Smoke

`scripts/plugin-smoke/nginx-manager.json` with fixture `scripts/plugin-smoke/fixtures/nginx-manager-mcp.mjs` (stateful Streamable HTTP MCP on loopback, Bearer check, SSE-framed `tools/list`): **ok, 19 steps** against `.tooling/bin/peckboard-1ccd1d7b`. Covers tools/list, `npm_status` / `npm_list_tools` / `npm_call` through the origin grant with the secret key, the fixture seeing Bearer + session id, the allowed `http` audit row, `npm_configure` answering with Settings, then a narrowed grant (no `secrets`): the `api_key` read is **denied**, reported by `npm_status` and audited. The re-grant also showed `shutdown` sending its `DELETE` to the fixture.

No core gap found.

## Not Done Here

- `docs/plugins/nginx-proxy-manager.md` (core docs) still describes `npm_configure` as storing the URL and key: C2.
- CI of `component-port` runs when the coordinator pushes it.

## Lines Changed

`git -C peck-plugins/nginx-manager diff --shortstat 67b22b5 3f85766 -- . ':(exclude)Cargo.lock'`: 12 files, +444 / −459 (new `manifest.json` 157, `.github/workflows/release.yml` 14; `src/manifest.rs` became a test module over `manifest.json`; `src/host.rs` 76 → 29; tests +150).

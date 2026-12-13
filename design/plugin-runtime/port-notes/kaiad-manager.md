# Port Notes: `kaiad-manager`

Card B1. Repository `.wt-plugin-runtime/peck-plugins/kaiad-manager`, branch `component-port`, base `c9a0246` (`PORT-BASES.md`), port commit `4904ca4`. Version 0.1.0 → 1.0.0. Rust, `wasm32-wasip2`, SDK tag `plugin-sdk-v1.0.0-rc.2` (no SDK fix). The crate is a near copy of nginx-manager; the port is the same (see `nginx-manager.md`), differences only below.

## Manifest

| Field                     | Value                                                                                                       | Why                                                                                                                                                            |
| ------------------------- | ----------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`            | `settings`, `secrets`, `http`                                                                               | Inventory §3.3: `http_request`, `get_plugin_setting` (+ `set_plugin_setting`, now gone)                                                                        |
| `secrets`                 | `api_key`                                                                                                   | The `kop_…` credential, `secret: true`                                                                                                                         |
| `network.origin_settings` | `base_url`                                                                                                  | Inventory §3.5: only the configured panel                                                                                                                      |
| `network.lan`, `loopback` | `true`                                                                                                      | Inventory §3.5 "self-hosted, LAN allowed" (a self-hosted Kaiad panel). Only the `base_url` origin is reachable; an operator may untick them for a public panel |
| `deadline_secs`           | 120                                                                                                         | Old `call_timeout_secs` 120 (`trigger_build`, deploys)                                                                                                         |
| `concurrency`             | 1                                                                                                           | Today's value                                                                                                                                                  |
| tools, settings           | `kaiad_status`, `kaiad_list_tools`, `kaiad_call`, `kaiad_configure`; `base_url` (`url`), `api_key` (secret) | Names, ids, schemas unchanged except `kaiad_configure` (no arguments now); `required` and tool `title` dropped as in nginx-manager                             |

Nothing beyond the inventory was needed. Imports: `get-plugin-setting`, `http-request`.

## Deviations From Old Behaviour (Release Notes)

- **`kaiad_configure` changes nothing**; it answers "kaiad_configure changes nothing: configure this in Settings. …" without a host call.
- **`config.json` no longer seeds** `base_url` / `api_key`; set them in Settings → Plugins → kaiad-manager.
- Messages that pointed to `kaiad_configure` / `config.json` (not configured, 401/403 from Kaiad) point to Settings.

## State Audit

`src/mcp_client.rs`: `SESSION: Mutex<Option<McpSession>>` (protocol version and, only on a stateful deployment, the session id; per instance) and `NEXT_ID: AtomicU64`. Same reasoning as nginx-manager: per-instance cache, rebuilt after a discarded instance or a settings change; Kaiad's stateless transport makes it a cache of the negotiated protocol version only. `concurrency` stays 1.

## Tests

`cargo test`: 24 (15 before). New: hooks/bad payload; `kaiad_status` against a fake **stateless** endpoint (two requests, Bearer token, no `mcp-session-id`, token not echoed); `kaiad_call` unwraps the remote text result; a denied `api_key` read is reported; `kaiad_configure` makes no host call; four `manifest.json` checks. Clippy (native and wasm32-wasip2, `-D warnings`) clean after the same pre-existing `manual_range_contains` fix.

## Smoke

`scripts/plugin-smoke/kaiad-manager.json` with fixture `scripts/plugin-smoke/fixtures/kaiad-mcp.mjs` (stateless Streamable HTTP MCP at `/mcp`, Bearer check): **ok, 17 steps**. Covers `kaiad_status`, `kaiad_list_tools` with `names` (found + missing), `kaiad_call`, the fixture seeing the Bearer credential and no session id, `kaiad_configure`, then a narrowed grant without `loopback`: `kaiad_call` to the loopback origin is **denied by the network guard** (MCP error containing "denied") and audited (`capability: http`, `outcome: denied`).

No core gap found.

## Not Done Here

- `docs/plugins/kaiad.md` still describes `kaiad_configure` as storing settings: C2.

## Lines Changed

`git -C peck-plugins/kaiad-manager diff --shortstat c9a0246 4904ca4 -- . ':(exclude)Cargo.lock'`: 12 files, +453 / −454.

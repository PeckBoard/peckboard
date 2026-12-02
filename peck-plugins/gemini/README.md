# Peckboard Gemini CLI Plugin

Trusted first-party provider that drives Google Gemini CLI in headless `stream-json` mode.

The runtime contract follows Gemini CLI's official headless interface: `--prompt`, `--output-format stream-json`, `--model`, and `--resume`. It translates `init`, `message`, `tool_use`, `tool_result`, `error`, and `result` events into Peckboard provider events. MCP servers are merged into project `.gemini/settings.json`; the Peckboard bearer token stays in the child environment.

Model discovery uses the CLI's ACP `initialize` + `session/new` handshake. `session/new` validates the configured login before returning `models.availableModels`, so unauthenticated static suggestions are never treated as a live account catalog. Discovery runs in an isolated temporary workspace with extensions disabled and the MCP allowlist restricted to a discovery-only sentinel. Failed probes use the last successful catalog from the plugin data store, then stable aliases (`auto`, `pro`, `flash`, `flash-lite`). Additional model IDs can be configured in provider settings. This contract was verified against `@google/gemini-cli` 0.72.0; older CLIs without the ACP model response fall back safely.

The built-in provider runs natively. A separately loaded WASM copy cannot create the isolated host workspace and uses the same last-good/seed fallback for its model catalog.

Gemini CLI does not expose mid-stream prompt injection in headless mode. Each Peckboard message starts one headless turn and resumes by the session ID from the prior `init` event. Interrupt sends a process kill through the provider host.

## Build

```bash
./build.sh
```

Output: `target/wasm32-unknown-unknown/release/peckboard_gemini_plugin.wasm`.

# AI Provider System

Peckboard uses a provider factory pattern for AI integration. The providers (antigravity, claude, codex, cursor, gemini, grok, kimi, mock, ollama, openai-compat) are trusted native code, outside the plugin capability model: each `peck-plugins/<id>/` crate builds natively (rlib), and at boot `src/plugin/crates.rs` registers a native `CrateAgentProvider` (`src/provider/crate_provider.rs`) around the crate's `send_turn`/`refresh_models` hooks, or around a signed `peckboard-provider-<id>` runner built from the same crate. Their host calls go through `dispatch_crate_host`, which refuses any call outside that provider's allow table. WASM plugins cannot register providers.

## Architecture

### Provider Trait

Every AI provider implements the `AgentProvider` trait
(`src/provider/agent.rs`). The provider owns the full lifecycle —
process/connection management, message sending, output parsing, tool handling,
and cleanup. All methods take `&self` and providers track per-session state
behind interior mutability, because the registry hands out
`Arc<dyn AgentProvider>`.

**Required methods:**

| Method                          | Description                                                                                                                                                                                        |
| ------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id()`                          | Stable provider id — the prefix in `provider:model` (e.g. `claude`, `mock`)                                                                                                                        |
| `send_message(ctx)`             | Begin ONE turn for `ctx.session_id`. Returns as soon as the run is scheduled; streaming happens in a background task, which reports the outcome on `ctx.completion_tx`                             |
| `cancel(session_id)`            | Cancel any in-flight run for the session (typically a hard kill)                                                                                                                                   |
| `interrupt(session_id)`         | Stop the in-flight run. Implementations MUST actually terminate it; this differs from `cancel` only in that the caller also appends an `interrupt` event so the UI can tell a user interrupt apart |
| `write_stdin(session_id, text)` | Deliver text to the run's input channel (e.g. an answer to a `ControlRequest`). `true` if delivery was attempted                                                                                   |
| `is_running(session_id)`        | Whether a run is currently in flight                                                                                                                                                               |
| `cleanup()`                     | Drop stale per-session state (e.g. exited processes)                                                                                                                                               |
| `shutdown()`                    | Tear down all in-flight runs — called on graceful shutdown                                                                                                                                         |

**Provided methods** (defaults any provider may override):

| Method                             | Default | Description                                                                                                                                                                         |
| ---------------------------------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `dynamic_models()`                 | `None`  | Settings-derived catalog that overrides the static `ProviderInfo` list. Called only on the read-only catalog path (`/api/models`, the MCP `list_models` tool), so a DB read is fine |
| `model_price(model_id)`            | `None`  | Published `(input, output)` USD per million tokens. `None` means unknown — never free                                                                                               |
| `shutdown_after_turn(session_id)`  | no-op   | Graceful exit once the current turn finishes, guaranteeing no `Crashed {reason: "interrupted"}` on the way out. What the MCP terminal-step tools use instead of `cancel`            |
| `wait_for_termination(session_id)` | returns | Block until the background run has fully wound down, including any synthetic Crashed from the cancel path                                                                           |
| `supports_mid_stream_injection()`  | `false` | `true` ⇒ a second `send_message` mid-turn is absorbed by the same live run, so the SessionManager dispatches straight through instead of persisting to `queued_messages`            |

There is no `spawn` / `resume` / `kill` trait method: one `send_message`
covers both the first turn and a resume (the dispatcher puts the stored
`conversation_id` on `SendMessageContext`), and killing a run is `cancel` or
`interrupt`. Providers translate their native output into `ProviderEvent`s and
feed them through the shared `emit_event` helper, which owns the event-log
append, `usage_events` rows, `conversation_id` persistence, and the WS
broadcast.

### Unified Stream Format

Providers parse their native output format and emit a unified stream of `ProviderEvent` values. Peckboard maps these directly to event log entries. The provider is responsible for this translation — Peckboard never sees raw provider-specific output.

**ProviderEvent kinds:**

| Kind             | Data                                     | Description                              |
| ---------------- | ---------------------------------------- | ---------------------------------------- |
| `Started`        | `{ model, conversation_id?, metadata? }` | Agent initialized                        |
| `Text`           | `{ text }`                               | Streamed text chunk                      |
| `ToolStart`      | `{ tool_use_id, name, input }`           | Agent invoked a tool                     |
| `ToolEnd`        | `{ tool_use_id, output?, error? }`       | Tool finished                            |
| `Completed`      | `{ conversation_id? }`                   | Agent finished normally                  |
| `Crashed`        | `{ reason, exit_code?, stderr? }`        | Agent failed                             |
| `ControlRequest` | `{ request_id, request_type, payload }`  | Agent requesting permission / user input |

**Mapping to event log:**

| ProviderEvent    | Event Log Kind                        |
| ---------------- | ------------------------------------- |
| `Started`        | `agent-start`                         |
| `Text`           | `agent-text`                          |
| `ToolStart`      | `agent-tool-start`                    |
| `ToolEnd`        | `agent-tool-end`                      |
| `Completed`      | `agent-end{status: 'complete'}`       |
| `Crashed`        | `agent-end{status: 'crashed'}`        |
| `ControlRequest` | `question` (for AskUserQuestion type) |

### Provider Registry

The registry holds every active AI provider. The ten first-party providers (antigravity, claude, codex, cursor, gemini, grok, kimi, mock, ollama, openai-compat) register native `CrateAgentProvider`s from `src/plugin/crates.rs`, either around the compiled-in crate or around a signed native package of it; installing or removing one toggles that provider. There are no third-party or WebAssembly providers: plugin components cannot register a provider.

**Registry operations:**

| Operation                      | Description                                                                                                                                                            |
| ------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `list_providers()`             | All registered providers with the models captured at init (cheap — no provider calls; used by dispatch/fan-out paths)                                                  |
| `list_providers_with_models()` | Same, but each provider's **effective** catalog: its `dynamic_models()` override when it has one, else the static list. What `/api/models` and MCP `list_models` serve |
| `get_provider(id)`             | Look up a provider by ID                                                                                                                                               |
| `list_all_models()`            | Flat list of all effective models across all providers, prefixed with provider ID                                                                                      |

**Model ID format:** `provider:model` (e.g. `claude:opus`, `claude:sonnet`, `openai:gpt-4o`)

The model picker in the UI groups models by provider.

### Spawn Config

Resolved per dispatch and handed to `send_message` as
`SendMessageContext.config` (`SpawnConfig`):

| Field             | Description                                                            |
| ----------------- | ---------------------------------------------------------------------- |
| `model`           | Model ID (without provider prefix — the provider knows its own models) |
| `effort`          | Optional effort/reasoning level                                        |
| `working_dir`     | Absolute path to working directory                                     |
| `mcp_config_path` | Path to MCP config JSON (if the provider supports MCP)                 |
| `env`             | Additional environment variables                                       |
| `permission_mode` | How to handle permission prompts (bypass, prompt-user, auto-deny)      |
| `timeout_ms`      | Turn timeout                                                           |
| `metadata`        | Provider-specific config (opaque to Peckboard)                         |

## First-Party: Claude CLI Plugin

Lives in `peck-plugins/claude`; core registers its native crate hooks through `src/plugin/crates.rs`.

Provider ID: `claude`

### Models

Discovered from:

1. Seeded aliases: `opus`, `sonnet`, `haiku`, `default`
2. Bedrock ARNs from environment (ANTHROPIC*DEFAULT*\*\_MODEL)
3. Model IDs seen in CLI transcripts

### Implementation

- Spawns `claude -p <msg> --output-format stream-json --verbose`
- Parses newline-delimited JSON from stdout
- Translates CLI events to `ProviderEvent` stream
- Writes `control_response` on stdin for permission prompts and question answers
- Supports `--resume <conversation_id>` for conversation continuity
- Supports `--mcp-config` for MCP tool exposure
- Supports `--effort` for reasoning budget control
- Supports `--permission-prompt-tool stdio` for interactive sessions
- Injects the Peckboard subagent rules into every Task/Agent subagent via a
  `SubagentStart` hook: `spawn_claude` writes a static
  `claude-subagent-context.json` next to the per-session MCP configs
  (`data_dir/worker-mcp/`), and `build_cli_args` folds a hook that `cat`s it
  into the single merged `--settings` value (shared with `autoCompactEnabled`
  — the CLI honours only the last `--settings` flag). Needed because
  `--append-system-prompt` reaches only the main loop, never subagents.

### CLI-Specific Behavior

- `system.init` event backfills `conversation_id` on the `Started` event
- Non-AskUserQuestion permission prompts auto-allowed (for workers)
- Soft interrupt writes a `control_request{subtype:'interrupt'}` on stdin
- Hard kill sends SIGTERM with timeout escalation to SIGKILL

## First-Party: Gemini CLI Plugin

Lives in `peck-plugins/gemini`; provider ID and model prefix: `gemini`.

- Installs the official `@google/gemini-cli` npm package; browsers can select only the fixed provider id, never an install command.
- Discovers authenticated model choices through ACP `initialize` and `session/new`, caches the last good catalog, and falls back to stable CLI aliases.
- Runs turns in headless `stream-json` mode and resumes with Gemini's session id.
- Uses Gemini's `.gemini/settings.json` MCP configuration for Peckboard and user-defined servers.
- Google sign-in uses Gemini CLI's supported `NO_BROWSER=true` manual authorization flow. Core bridges the vendor URL and authorization code through a PTY; readiness requires a successful ACP `session/new` response with a nonempty session id, without sending a model prompt. Direct Gemini API keys are not a Peckboard provider transport.

## Provider Host Calls

Provider crates reach core through one native entry point, `dispatch_crate_host` (`src/provider/crate_provider.rs`), using the host-function names of the old plugin ABI (`peckboard_register_provider`, `peckboard_emit_provider_event`, `peckboard_provider_spawn`, …). The implementations live in `PluginProviderRuntime` (`src/provider/plugin_provider.rs`): registration and validation (`ProviderRegistration`), event emission through the shared `emit_event`, cooperative stop polling, host-owned CLI children (spawn, read a line, write stdin, kill; cwd pinned to the session folder), per-session MCP config paths, mid-stream message hand-off, account environment and probes.

Providers are **trusted native code**: they run outside the plugin capability model (no consent, no capability guard, no plugin audit log, not the plugin exec profile). As defence in depth for the host-call surface only, `dispatch_crate_host` checks a per-provider allow table: `BASE_HOST_CALLS` (register, emit an event, poll the stop flag, MCP config, own settings, `store_put` / `store_get`) plus `extra_host_calls(provider_id)` for that provider (for example claude's CLI-child and account calls, antigravity's permission-request calls). Any other call, and any call from an id outside the ten, is refused with `{"error":"host function X is not allowed for provider Y"}` and a `warn` log. Each provider's table is pinned by a test (`provider::crate_provider::tests::*_host_call_table`).

A signed native package (`peckboard-provider-<id>`, see `src/plugin/provider_packages.rs` and `src/provider/packaged_provider.rs`) runs the same crate as a separate runner process speaking `peck-provider-protocol`; the runner's host calls come back over that protocol and are answered by the same host-call path. The per-turn send budget `--provider-send-timeout-secs` / `PECKBOARD_PROVIDER_SEND_TIMEOUT_SECS` is still accepted but has no effect.

There are no `provider.*` plugin hooks: provider turns are not dispatched through the plugin system.

## Model Resolution (Updated)

Model IDs are now `provider:model` format. Resolution precedence is unchanged:

1. `card.model` (e.g. `claude:opus`)
2. Workflow step's `model`
3. `project.model`
4. Config `defaultProjectModel`
5. Config `defaultProvider` + that provider's default model

If a model string has no provider prefix, it's assumed to be the default provider.

## Config Changes

| Property            | Default | Description                                              |
| ------------------- | ------- | -------------------------------------------------------- |
| defaultProvider     | claude  | Provider used when no prefix specified                   |
| defaultSessionModel | (unset) | Default model for plain sessions (provider:model format) |
| defaultProjectModel | (unset) | Default model for workers (provider:model format)        |

---
title: Plugin Author Guide
parent: Plugins
nav_order: 5
---

# Plugin Author Guide

A PeckBoard plugin is one WebAssembly component: your code, compiled for the `peckboard:plugin` contract, with a JSON manifest stored inside the file. The manifest says what the plugin needs — capabilities such as the key/value store or HTTP to one host — and PeckBoard refuses every call outside what the operator granted. This page covers writing a plugin in TypeScript or Rust, the manifest and capability reference, what the sandbox enforces, and how to build, test and publish the result.

## How a Plugin Is Built

```mermaid
graph LR
  S[Your code: TypeScript or Rust] --> C[component.wasm]
  C --> P[peck-plugin pack]
  M[manifest.json] --> P
  P --> D[dist/id.wasm]
  D --> I[PeckBoard install: checks, operator grant]
```

The contract is the WIT world `peckboard:plugin@1.0.0` in [`peckboard-plugin-sdk/wit/plugin.wit`](https://github.com/PeckBoard/peckboard/blob/main/peckboard-plugin-sdk/wit/plugin.wit). A component exports three functions:

| Export                         | Called                                                                                                          |
| ------------------------------ | --------------------------------------------------------------------------------------------------------------- |
| `setup() -> result<_, string>` | Once per instance, before its first `handle`. An error discards the instance and fails the call that needed it. |
| `handle(hook, payload)`        | Once per hook delivery. `payload` and the result are JSON strings.                                              |
| `shutdown()`                   | Best effort, when an idle instance is dropped at unload.                                                        |

The export is `setup`, not `init`. Imports are grouped into one WIT interface per capability (`store`, `http`, `sessions-read`, …). Every import has the same shape, `func(input: string) -> result<string, string>`: a JSON string in, a JSON string out, and an error string for a denial or a failure. `peck-plugin pack` writes the manifest into the component's custom section `peckboard-manifest`.

The SDK lives in [`peckboard-plugin-sdk/`](https://github.com/PeckBoard/peckboard/tree/main/peckboard-plugin-sdk) and is published under git tags `plugin-sdk-v<version>`. The current tag is **`plugin-sdk-v1.0.0-rc.3`**, used in every example below. The tool binary, the Rust crate and the npm tarball of one tag belong together: take all three from the same tag.

## Quick Start: TypeScript

Install the tool once (it needs a Rust toolchain):

```sh
cargo install --locked --git https://github.com/PeckBoard/peckboard \
  --tag plugin-sdk-v1.0.0-rc.3 peckboard-plugin-tool
```

`package.json`:

```json
{
  "type": "module",
  "scripts": { "build": "peck-plugin-build" },
  "dependencies": {
    "peckboard-plugin-sdk": "https://github.com/PeckBoard/peckboard/releases/download/plugin-sdk-v1.0.0-rc.3/peckboard-plugin-sdk.tgz"
  }
}
```

`src/index.ts` exports `handle` and, optionally, `setup` and `shutdown`. This plugin goes with the [example manifest](#a-complete-example) below:

```ts
import {
  Verdict,
  getSetting,
  hostCall,
  httpRequest,
} from "peckboard-plugin-sdk";

const PAGE = "<!doctype html><title>Notes</title><h1>Notes</h1>";

export function handle(hook: string, payload: string): unknown {
  const p = JSON.parse(payload);
  switch (hook) {
    case "mcp.tool.invoke": {
      const { key, text } = p.arguments;
      hostCall("store_put", { collection: "notes", key, data: { text } });
      return Verdict.allow({ saved: key });
    }
    case "http.request.before":
      return Verdict.allow({
        headers: { "content-type": "text/html; charset=utf-8" },
        body: PAGE,
      });
    case "http.request.authed":
      if (p.method === "DELETE") {
        hostCall("store_delete", { collection: "notes", key: p.params.id });
        return Verdict.allow({ status: 204, body: "" });
      }
      return Verdict.allow({
        body: hostCall("store_list", { collection: "notes" }).items,
      });
    case "schedule.fire": {
      const url = getSetting("webhook_url");
      if (url) httpRequest({ url, method: "POST", body: '{"ping":true}' });
      return Verdict.skip();
    }
    default:
      return Verdict.skip();
  }
}
```

Build:

```sh
npm install                                          # first time; commit package-lock.json
npm ci                                               # every later build, and in CI
PECK_PLUGIN=$(command -v peck-plugin) npm run build  # → dist/<id>.wasm, packed and checked
```

**Commit `package-lock.json`** and build with `npm ci`. jco depends on its JavaScript engines through caret ranges, so an install without the lock file can pick an engine the SDK was not tested with.

<details markdown="1">
<summary>The TypeScript SDK in detail</summary>

Exports of `peckboard-plugin-sdk`:

| Export                                                         | What it does                                                                                                                                          |
| -------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `hostCall(name, input?)`                                       | Calls a host function (`"store_put"` or `"peckboard_store_put"`) with a JSON input; returns the parsed reply. Throws `HostError`.                     |
| `hostCallRaw(name, input)`                                     | The same on strings; returns the reply unparsed.                                                                                                      |
| `HostError`                                                    | Thrown on a denial (`denied: …`), a failed operation, or a reply with an `error` field. `hostFunction` names the function.                            |
| `log(level, message)`                                          | Writes to the PeckBoard log (`debug`, `info`, `warn`, `error`). Never throws.                                                                         |
| `getSetting(key)`                                              | One of the plugin's settings; `null` when unset.                                                                                                      |
| `httpRequest(input)`                                           | Brokered HTTP (see [HTTP](#http)).                                                                                                                    |
| `callerScope()`                                                | Who the current call acts for.                                                                                                                        |
| `networkGrant()`                                               | The plugin's own effective network grant (see [Your Own Network Grant](#your-own-network-grant)).                                                     |
| `Verdict.allow(payload?)`, `.cancel(reason, data?)`, `.skip()` | Hook answers (see [Hooks](#hooks)).                                                                                                                   |
| `setHostFunctionsForTesting(table)`                            | Installs fake host functions for unit tests outside a component. Keys with or without `peckboard_`; each takes and returns a string, throws on error. |

Host function names are the contract functions in snake case (`store_put`, `list_cards`, `read_path`, …). Calling one the component does not import throws `host function '<name>' is not imported by this component: the manifest does not request its capability (or marks it hooks_only), or the plugin's code does not name it; …`.

`handle` may return a string (passed through) or any other value (serialized as JSON; `undefined` becomes `null`). A thrown error fails the call with its message. **Exports and host calls are synchronous**: an export that returns a `Promise` fails with `returned a Promise; plugin exports must be synchronous`, so drop `async` / `await`.

`peck-plugin-build` options: `--entry` (default `src/index.ts`), `--manifest` (default `manifest.json`), `--out` / `-o` (default `dist/<id>.wasm`), `--peck-plugin <path>` (else `$PECK_PLUGIN`, else `peck-plugin` on `PATH`), `--backend quickjs|starlingmonkey`, `--keep` (keep the `.peck-build/` work directory; add that directory to `.gitignore`) and `--list-imports` (print the host functions the build would import, then stop).

**A TypeScript component imports only the host functions your code names.** The build bundles your entry once with Rolldown and imports a function when the bundle contains its name as a string literal (or a template literal without expressions): `"store_put"` or `"peckboard_store_put"`. SDK helpers count by the name they carry (`getSetting` imports `get_plugin_setting`, `httpRequest` imports `http_request`), and QuickJS builds always import `log` (the SDK's `console`). A name built at run time is invisible to that scan: list it in `package.json` under `"peckPlugin": { "imports": ["store_put"] }` (legacy names or `interface#function`). A named function whose capability the manifest does not request, or marks `hooks_only`, stops the build: `src code references host function 'create_card' (capability 'cards'), which the manifest does not request`. The build prints the result (`peck-plugin-build: imported host functions: get_plugin_setting, http_request, log`).

The build runs `peck-plugin imports` to learn which functions the manifest allows, `peck-plugin wit --functions <names>` to narrow the contract to exactly those, generates an entry that registers them for `hostCall`, runs `jco componentize`, then `peck-plugin pack`. It needs a `peck-plugin` from the same SDK tag: an older one without the `imports` subcommand fails with "update peck-plugin to the SDK's tag".

If you depend on a local SDK checkout through `file:`, add `install-links=false` to `.npmrc`; npm otherwise copies the package and keeps using a stale copy. `peck-plugin check --repo` refuses such a dependency, so it never reaches a release build.

</details>

## Quick Start: Rust

`Cargo.toml`:

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
peckboard-plugin-sdk = { git = "https://github.com/PeckBoard/peckboard", tag = "plugin-sdk-v1.0.0-rc.3" }
serde_json = "1"

[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
panic = "abort"
strip = "debuginfo"
```

Use `strip = "debuginfo"` as the SDK's own fixture does, not `strip = true`.

`src/lib.rs`, the same plugin as the TypeScript one:

```rust
use peckboard_plugin_sdk::{Plugin, Verdict, export_plugin, host};
use serde_json::{Value, json};

const PAGE: &str = "<!doctype html><title>Notes</title><h1>Notes</h1>";

struct HelloNotes;

impl Plugin for HelloNotes {
    fn handle(hook: String, payload: String) -> Result<String, String> {
        let p: Value = serde_json::from_str(&payload).map_err(|e| e.to_string())?;
        let verdict = match hook.as_str() {
            "mcp.tool.invoke" => {
                let args = &p["arguments"];
                host::store_put(&json!({
                    "collection": "notes", "key": args["key"], "data": { "text": args["text"] }
                }))?;
                Verdict::allow_with(json!({ "saved": args["key"] }))
            }
            "http.request.before" => Verdict::allow_with(json!({
                "headers": { "content-type": "text/html; charset=utf-8" },
                "body": PAGE,
            })),
            "http.request.authed" if p["method"] == "DELETE" => {
                host::store_delete(&json!({ "collection": "notes", "key": p["params"]["id"] }))?;
                Verdict::allow_with(json!({ "status": 204, "body": "" }))
            }
            "http.request.authed" => {
                let list = host::store_list(&json!({ "collection": "notes" }))?;
                Verdict::allow_with(json!({ "body": list["items"] }))
            }
            "schedule.fire" => {
                let url = host::get_plugin_setting(&json!({ "key": "webhook_url" }))?;
                if let Some(url) = url["value"].as_str() {
                    host::http_request(&json!({ "url": url, "method": "POST", "body": "{\"ping\":true}" }))?;
                }
                Verdict::skip()
            }
            _ => Verdict::skip(),
        };
        Ok(verdict.to_json())
    }
}

export_plugin!(HelloNotes);
```

Build and pack:

```sh
rustup target add wasm32-wasip2
cargo build --release --target wasm32-wasip2
peck-plugin pack target/wasm32-wasip2/release/<crate_name>.wasm manifest.json -o dist/<id>.wasm
```

<details markdown="1">
<summary>The Rust SDK in detail</summary>

- **`Plugin`** has `setup() -> Result<(), String>` (default: does nothing), `handle(hook, payload) -> Result<String, String>` and `shutdown()` (default: does nothing). **`export_plugin!(Type)`** exports them. Use it once per `cdylib` crate; the crate must depend on the SDK under its own name, `peckboard-plugin-sdk`.
- **`host::<name>(&input)`** exists for every contract import, named after the function in snake case (`host::store_put`, `host::http_request`, `host::list_cards`, …). It serializes `input`, calls the import and returns the reply as a `serde_json::Value`. A denial, a failed operation or a reply with an `error` field becomes `Err(String)`. **`host::raw::<name>(&str)`** does the same on strings. Helpers: `host::log_at(level, message)` (never fails), `host::scope()` (the caller scope), `host::network_grant()` (the plugin's own network grant, see [Your Own Network Grant](#your-own-network-grant)), `host::parse_reply`.
- **Only the functions you call become imports** of the component, so `peck-plugin check` compares exactly those with the manifest.
- **`Verdict`**: `allow()`, `allow_with(payload)`, `cancel(reason)`, `cancel_with(reason, data)`, `skip()`, and `to_json()` for the string `handle` returns.
- **Native tests** (`cargo test` on your machine's target) send host calls to a per-thread handler: `host::mock::set(|name, input| …)` receives the snake-case name and the raw input and returns the raw reply; `host::mock::clear()` removes it. Without a handler a host call fails with a message naming `host::mock::set`.
- **Randomness**: use the `getrandom` crate or anything built on it (`uuid` with `v4`, `rand`). On `wasm32-wasip2` it reads the host's `wasi:random/random`, so every instance gets its own values. `std`'s `HashMap` seeds differ per instance too.

</details>

## The Manifest

`manifest.json` sits at the root of the plugin repository. Unknown fields are refused, and `peck-plugin pack` reports every broken rule at once. The machine-readable schema is [`manifest/manifest.schema.json`](https://github.com/PeckBoard/peckboard/blob/main/peckboard-plugin-sdk/manifest/manifest.schema.json).

| Field           | Default  | Rule                                                                                                                                                                                                    |
| --------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`            | required | 1-64 lowercase letters, digits or `-`; not starting or ending with `-`.                                                                                                                                 |
| `name`          | required | Display name, not empty.                                                                                                                                                                                |
| `version`       | required | Semantic version `1.2.3`, optionally with a pre-release (`1.2.3-rc.1`).                                                                                                                                 |
| `description`   | `""`     | One line.                                                                                                                                                                                               |
| `capabilities`  | `[]`     | Capability ids (see [Capabilities](#capabilities)).                                                                                                                                                     |
| `hooks_only`    | `[]`     | Capabilities requested only so hooks receive their payloads; each must be in `capabilities` and needed by a subscribed hook. See [Capabilities Used Only for Hooks](#capabilities-used-only-for-hooks). |
| `hooks`         | `[]`     | Hook names (see [Hooks](#hooks)), no duplicates; each needs the capabilities its payload exposes.                                                                                                       |
| `settings`      | `[]`     | Settings shown in the Settings form; needs `settings`.                                                                                                                                                  |
| `secrets`       | `[]`     | Ids of secret settings the plugin reads; needs `secrets`, and `secrets` needs at least one entry.                                                                                                       |
| `network`       | empty    | `{hosts, origin_settings, origin_list_settings, loopback, lan}`; required by, and only allowed with, `http`.                                                                                            |
| `exec`          | empty    | `{programs, env, network_programs}`; `programs` required by, and only allowed with, `exec`; `env` needs `exec` or `exec.any`; `network_programs` (each in `programs`) needs `exec-network`.             |
| `paths`         | `[]`     | `[{prefix, mode}]`; required by, and only allowed with, `paths`.                                                                                                                                        |
| `ssh`           | empty    | `{hosts}`; required by, and only allowed with, `ssh`.                                                                                                                                                   |
| `mcp_tools`     | `[]`     | `[{name, description, input_schema}]`; needs hook `mcp.tool.invoke`.                                                                                                                                    |
| `routes`        | empty    | `{public, authed}`, each `[{method, path}]`; `public` needs hook `http.request.before`, `authed` needs `http.request.authed`.                                                                           |
| `ui`            | empty    | `{items, connect, popups}`.                                                                                                                                                                             |
| `schedules`     | `[]`     | `[{name, every_secs}]`, unique names, `every_secs` at least 5; needs hook `schedule.fire`, and that hook needs a schedule.                                                                              |
| `concurrency`   | `1`      | Instance pool size, 1-16.                                                                                                                                                                               |
| `memory_mib`    | `128`    | Memory budget per instance across all its memories, 16-512 MiB.                                                                                                                                         |
| `deadline_secs` | `15`     | Per-call deadline, 1-610 seconds.                                                                                                                                                                       |

The component manifest has no `stability` field; stability belongs to the [registry entry](#publishing).

### A Complete Example

The manifest the quick-start plugins go with; `peck-plugin pack` accepts it:

```json
{
  "id": "hello-notes",
  "name": "Hello Notes",
  "version": "1.0.0",
  "description": "Keeps short notes, shows them on a page and pings a webhook every hour.",
  "concurrency": 2,
  "deadline_secs": 30,
  "capabilities": ["store", "settings", "http", "user-authority"],
  "hooks": [
    "mcp.tool.invoke",
    "http.request.before",
    "http.request.authed",
    "schedule.fire"
  ],
  "settings": [
    {
      "id": "webhook_url",
      "label": "Webhook URL",
      "type": "url",
      "description": "Receives an hourly ping.",
      "placeholder": "https://example.com/hook"
    },
    {
      "id": "last_ping",
      "type": "string",
      "plugin_writable": true,
      "hidden": true
    }
  ],
  "network": { "origin_settings": ["webhook_url"] },
  "mcp_tools": [
    {
      "name": "note_add",
      "description": "Save a note under a key.",
      "input_schema": {
        "type": "object",
        "properties": {
          "key": { "type": "string" },
          "text": { "type": "string" }
        },
        "required": ["key", "text"]
      }
    }
  ],
  "routes": {
    "public": [{ "method": "GET", "path": "/plugin-api/v1/hello-notes" }],
    "authed": [
      { "method": "GET", "path": "/api/plugin-ui/hello-notes/notes" },
      { "method": "DELETE", "path": "/api/plugin-ui/hello-notes/notes/:id" }
    ]
  },
  "ui": {
    "items": [
      {
        "kind": "sidebar",
        "id": "hello-notes",
        "label": "Notes",
        "path": "/plugin-api/v1/hello-notes"
      }
    ]
  },
  "schedules": [{ "name": "ping", "every_secs": 3600 }]
}
```

### Settings

A setting is `{id, label, description, type, placeholder, options, default, secret, plugin_writable, hidden}`; only `id` is required. `type` is `string` (the default), `text`, `number`, `boolean`, `url`, `select` (needs `options`, a list of strings), `string_list` or `key_value_list` (a list of `{key, value}` pairs).

| Flag              | Meaning                                                                                                                  |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------ |
| `secret`          | Written only by the operator. The plugin reads it only when its id is listed under `secrets` and granted.                |
| `plugin_writable` | The plugin may write it with `set-plugin-setting`. Not allowed on a secret or an origin setting.                         |
| `hidden`          | Not rendered in the Settings form. Only together with `plugin_writable`, for state the plugin keeps (`last_ping` above). |

The plugin reads any non-secret setting its current manifest declares with `get-plugin-setting` (`{key}` → `{value}`, `null` when unset; a key the manifest does not declare is refused, even when a value is stored under it from an earlier version) and writes only `plugin_writable` ones (`{key, value}`; a `null` value deletes). Origin settings (those named in `network.origin_settings` or `network.origin_list_settings`) and secrets are written only by the operator, in Settings or through the admin settings API. **An origin setting cannot be secret**: a URL that must stay secret has to be reached through fixed `network.hosts` instead. A `key_value_list` origin setting has its values checked as `http(s)` URLs when the operator saves it; a `string_list` one is not, and the guard ignores entries that are not `http(s)` origins.

### Routes and UI

A route `path` is the **full request path**. Public routes live under `/plugin-api/` and are served without login. Authed routes live under `/api/plugin-ui/`, are served to logged-in users, and only while the plugin is granted `user-authority`. Put authed routes under `/api/plugin-ui/<id>/`: that is the only prefix your page can reach (see [What a Plugin Page May Load](#what-a-plugin-page-may-load)).

| Pattern                      | Matches                     | `params`            |
| ---------------------------- | --------------------------- | ------------------- |
| `/plugin-api/v1/notes`       | exactly that path           | `{}`                |
| `/api/plugin-ui/x/notes/:id` | `/api/plugin-ui/x/notes/42` | `{"id": "42"}`      |
| `/plugin-api/x/*rest`        | `/plugin-api/x/a/b/c`       | `{"rest": "a/b/c"}` |

`method` is an HTTP method (any case) or `*`. A bare trailing `*` captures the rest under the key `*`.

`ui.items` entries are `{kind, id, label, path, icon?, repo_scoped?}`; a `panel` may use `title` instead of `label`. `kind` is `sidebar` (left rail), `project` (project page), `session` (session page), `folder` (folders page) or `panel` (a modal). `path` must be a `/plugin-api/…` page with no `..`, backslash or `://`, and `icon` an inline `<svg …>` of at most 8,192 bytes. An item that breaks these rules is dropped with a warning in the server log. `ui.connect` lists `http(s)://host[:port]` origins your pages may fetch from, and `ui.popups: true` lets them open popups.

`mcp_tools` names must be lowercase letters, digits and `_`, at most 64 characters. The server drops any other name, and when two plugins declare the same name the first one keeps it. The tools of a plugin that requests `sessions-control` are hidden from worker sessions.

## Capabilities

A capability unlocks one WIT interface, or part of one, and nothing else. The operator may grant less than you request: they can drop a capability, a host, a program, a path, an SSH host or a secret. Code that reads an optional setting or secret should catch the error and carry on.

| Capability             | Unlocks (`interface#function`)                                                                                                                        | Requires             | Parameters                  |
| ---------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------- | --------------------------- |
| `store`                | `store#store-put`, `store-get`, `store-list`, `store-delete`, `store-put-if-absent`                                                                   |                      |                             |
| `settings`             | `settings#get-plugin-setting`, `set-plugin-setting`                                                                                                   |                      | `settings`                  |
| `secrets`              | reading secret settings (no import of its own)                                                                                                        | `settings`           | `secrets`                   |
| `http`                 | `http#http-request`                                                                                                                                   |                      | `network`                   |
| `exec`                 | `exec#exec` (programs named in the grant)                                                                                                             |                      | `exec.programs`, `exec.env` |
| `exec.any`             | `exec#exec-any` (any program)                                                                                                                         |                      | `exec.env`                  |
| `exec-user-env`        | programs also get the user's custom variables                                                                                                         | `exec` or `exec.any` |                             |
| `exec-home-read`       | programs may read the whole home directory                                                                                                            | `exec` or `exec.any` |                             |
| `exec-real-home`       | programs get the real home directory as `HOME`; reads stay limited to granted paths                                                                   | `exec` or `exec.any` |                             |
| `exec-folders`         | programs may run in a Peckboard folder the call names (`folder_id`), which they may read                                                              | `exec` or `exec.any` |                             |
| `exec-network`         | programs may open network connections (all of them, or only those in `exec.network_programs`)                                                         | `exec` or `exec.any` | `exec.network_programs`     |
| `files-read`           | `files#list-project-files`, `read-file`, `read-file-base64` (the caller's folder)                                                                     |                      |                             |
| `files-write`          | `files#write-file` (the caller's folder)                                                                                                              |                      |                             |
| `paths`                | `paths#read-path`, `write-path`, `list-path`                                                                                                          |                      | `paths`                     |
| `ssh`                  | `ssh#ssh-probe`, `ssh-exec`, `ssh-read-file`, `ssh-write-file`                                                                                        |                      | `ssh.hosts`                 |
| `ssh-keys`             | `ssh-keys#ssh-key-list`, and a vault key (`auth.key_id`) in SSH calls                                                                                 | `ssh`                |                             |
| `sessions-read`        | `sessions-read#get-session`, `list-sessions`, `list-sessions-brief`, `session-events`, `read-session-events`, `list-all-sessions`                     |                      |                             |
| `sessions-write`       | `sessions-write#create-session`, `session-meta-set`, `set-session-system-prompt`, `dispatch-capture`, `resume-session`, `deliver-message`             |                      |                             |
| `sessions-control`     | `sessions-control#interrupt-session`, `terminate-agent`, `clear-session`, `set-session-model`, `send-message`                                         |                      |                             |
| `sessions-orchestrate` | `sessions-orchestrate#orchestrate-send`, `orchestrate-terminate`, `orchestrate-create-session`, `orchestrate-session-state`, `orchestrate-set-prompt` |                      |                             |
| `questions`            | `questions#ask-user`, `get-answer`, `session-questions`, `answer-question`                                                                            |                      |                             |
| `cards`                | `cards#list-cards`, `create-card`, `update-card`                                                                                                      |                      |                             |
| `projects`             | `projects#list-projects`, `list-folders`                                                                                                              |                      |                             |
| `models`               | `models#list-models`                                                                                                                                  |                      |                             |
| `browser-runs`         | `browser-runs#browser-runs`, `browser-run`, `browser-run-dom`, `browser-run-frame`                                                                    |                      |                             |
| `user-authority`       | serving authed routes, acting as the logged-in user while doing so (no import of its own)                                                             |                      |                             |

Three imports need no capability: `scope#caller-scope` (who the call acts for), `scope#granted-network` (the plugin's own network grant, see [Your Own Network Grant](#your-own-network-grant)) and `log#log` (input `{level, message}`). `scope` and `log` are interfaces, not capabilities.

### Capabilities Used Only for Hooks

Some hooks need a capability only because their payload exposes its data: `card.step.after` needs `cards`, `session.agent.ended` needs `sessions-read`. A plugin that only listens should list such a capability in `hooks_only` too:

```json
{
  "capabilities": ["store", "cards"],
  "hooks_only": ["cards"],
  "hooks": ["card.step.after"]
}
```

The operator still grants `cards` (the consent screen adds "(only to receive event details; it cannot use them)"), and the hook is delivered, but the plugin can call none of the capability's functions: `pack`, `check` and install refuse a component that imports one (`import '…#create-card' belongs to capability 'cards', which the manifest marks hooks_only (hook payloads only, no host functions)`), and the guard refuses such a call. Each entry must be in `capabilities` and needed by a subscribed hook (`hooks_only capability 'cards' is not needed by any subscribed hook`). `peck-plugin wit` leaves those functions out, and `peck-plugin inspect` prints `hooks_only: cards`.

A hook is delivered only while the grant holds every capability its payload needs, `hooks_only` ones included: when the operator leaves `cards` out (narrowing the grant is accepted), `card.step.after` is simply not delivered. The plugin is not told; the first refusal of each hook is recorded once in the audit log as `hook-delivery`.

<details markdown="1">
<summary>Parameters: network, programs, paths, SSH</summary>

**`network`** (capability `http`):

| Key                    | Meaning                                                                                                                                                                                                                                                                                                                                                                 |
| ---------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `hosts`                | Host patterns: `api.example.com`, `*.example.com` (any subdomain, not the apex), an IP literal (`10.0.0.5`, `[fd00::1]`), each with an optional `:port`; `*` means any host. Lowercase.                                                                                                                                                                                 |
| `origin_settings`      | Ids of settings whose value is a URL; that URL's origin (scheme, host, port) is allowed. Read again on every request, so an operator change applies at once.                                                                                                                                                                                                            |
| `origin_list_settings` | Ids of settings whose value is a list of URLs the operator types (for example printer addresses): a `string_list` (each entry a URL) or a `key_value_list` (each value a URL). Each entry's origin is allowed, with the same rules as `origin_settings`. Such a setting cannot be secret, `plugin_writable`, or also in `origin_settings`. Satisfies `http` on its own. |
| `loopback`             | Allow loopback addresses (`127.0.0.0/8`, `::1`).                                                                                                                                                                                                                                                                                                                        |
| `lan`                  | Allow private, link-local, unique-local and shared (CGNAT) addresses.                                                                                                                                                                                                                                                                                                   |

Host patterns are checked first, then **every** address the name resolves to: public addresses always pass, loopback only with `loopback`, private ones only with `lan`. Unspecified, multicast, broadcast, documentation, benchmarking, reserved and cloud-metadata addresses never pass. IPv6 forms that embed an IPv4 address (mapped, NAT64, 6to4) are judged by that address. `lan` and `loopback` therefore open only the hosts and origins you also list.

**`exec`**: `programs` are bare program names (letters, digits, `-`, `_`, `.`, `+`; no path), looked up on PeckBoard's `PATH`. `env` lists environment variable names your plugin may pass to programs (see [Programs](#programs)). `network_programs` (needs `exec-network`; omitted when empty) names the programs from `programs` that may open network connections; the others run with the network closed. Empty means every program may, as before, and the consent screen then warns the operator that this is broad; the operator may narrow the list (`Grant.exec_network_programs`). Example: `{"programs": ["curl", "orca-slicer"], "network_programs": ["curl"]}`. The decision is made for the program your plugin starts, and its child programs inherit it: a networked program that can run others (a `git` alias such as `git -c alias.x='!sh …'`, `ssh -o ProxyCommand=…`, `make`, a shell) gives the network to anything it starts. Where you can, list only programs whose arguments cannot make them start others. The consent screen tells the operator this ("and any program they start").

**`paths`**: `[{prefix, mode}]`. `prefix` is absolute (`/srv/data`, `C:\data`) or under the home directory (`~/…`), with no `.` or `..` components. `mode` is `read` (`read-path`, `list-path`), `write` (`write-path`) or `read-write`. Symlinks cannot lead out of a prefix. A prefix that does not exist cannot be created by the plugin.

**`ssh`**: `hosts` takes the same host patterns as `network.hosts`; the port defaults to 22. A call that names a vault key (`auth.key_id`) also needs `ssh-keys`.

**`secrets`**: the ids of settings marked `secret: true`.

</details>

## Hooks

A hook is a point where PeckBoard calls your `handle(hook, payload)`. [Session Hooks]({{ "/session-hooks.html" | relative_url }}) shows where they fire in a session's life. The component manifest accepts exactly these 16:

| Hook                      | Needs            | Payload                                                                         | Your answer                                                                                         |
| ------------------------- | ---------------- | ------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| `mcp.tool.invoke`         |                  | `{tool, arguments, context}`                                                    | `allow` with the tool result as payload; `cancel` becomes a tool error; `skip` is an error too.     |
| `http.request.before`     |                  | `{method, path, query, headers, body, params}`                                  | `allow` with the response; `cancel` gives a 500 with the reason; `skip` lets the next plugin try.   |
| `http.request.authed`     |                  | the same plus `user: {id}`                                                      | the same. Served only while `user-authority` is granted.                                            |
| `timer.tick`              |                  | `{now}` (RFC 3339), about every 30 s                                            | ignored.                                                                                            |
| `schedule.fire`           |                  | `{name}` of the schedule                                                        | ignored; an error counts the firing as failed.                                                      |
| `session.message.before`  | `sessions-read`  | `{session_id, text, model, effort, cheap_model}`                                | `allow` (optionally with a changed `text`), `cancel` (the plugin takes the turn), or `skip`.        |
| `session.agent.ended`     | `sessions-read`  | `{session_id, session_name, is_worker, outcome, reason?}`                       | ignored.                                                                                            |
| `session.prehatch.answer` | `sessions-write` | `{chat_session_id, temp_session_id, token, answer, rejected}`                   | `cancel` = the plugin handled it; `allow` / `skip` = PeckBoard's default.                           |
| `session.prehatch.cancel` | `sessions-write` | `{session_id, temp_session_id, text}`                                           | `cancel` = the plugin handled it; `allow` / `skip` = PeckBoard's default.                           |
| `session.user.answer`     | `questions`      | `{asker_session_id, project_id, qa_text}`                                       | ignored.                                                                                            |
| `question.pending`        | `questions`      | `{session_id, session_name, preview}`                                           | ignored.                                                                                            |
| `card.step.after`         | `cards`          | `{card_id, card_title, project_id, project_name, old_step, new_step, terminal}` | ignored.                                                                                            |
| `project.paused`          | `projects`       | `{project_id, project_name, reason, source}`                                    | ignored.                                                                                            |
| `worker.blocked`          | `projects`       | `{card_id, card_title, project_id, project_name, reason}`                       | ignored.                                                                                            |
| `terminal.hosts.list`     | `ssh`            | `{}`                                                                            | `allow` with `{hosts: [{id, label, hostname, username, port, tags?}]}`.                             |
| `terminal.host.resolve`   | `ssh`            | `{host_id}`                                                                     | `allow` with `{label, conn: {host, port, username, auth, known_host?}}`, or `cancel` with a reason. |

"Needs" is the capability a subscription must request: `pack` and install refuse a hook without it. A verdict is JSON:

```json
{ "verdict": "allow", "payload": { "any": "json" } }
{ "verdict": "cancel", "reason": "why", "data": { "optional": true } }
{ "verdict": "skip" }
```

An HTTP response payload is `{status, headers, body}`: `status` defaults to 200 and must be 200-599 (anything else is answered 502), a string `body` is sent as is, any other JSON `body` is serialized with `content-type: application/json` unless you set one. Only these response headers reach the browser: `content-type`, `content-length` (when it matches the body), `cache-control`, `etag`, `last-modified`, `content-disposition` (`attachment` / `inline`, filename sanitised), `content-language`, `vary`, `retry-after`, your own `content-security-policy`, `location` when it is a relative path to one of your own routes, the CORS headers `access-control-allow-origin`, `-allow-methods`, `-allow-headers`, `-expose-headers` and `-max-age` (never `-allow-credentials`), and `www-authenticate` with the `Bearer` scheme only; `x-content-type-options: nosniff` is always added and every other header (cookies, `access-control-allow-credentials`, a Basic / Digest challenge, service-worker scope, `refresh`, `link`, …) is dropped. Request `headers` keys are lowercase, `body` is the request body as UTF-8 text, `query` is the query string, and `params` holds the [path pattern](#routes-and-ui) captures; a path with a `..` segment (also percent-encoded) never reaches you (400). A route that overlaps a route of a plugin installed earlier is not served for your plugin (consent lists it as "will not be served"), so use paths of your own. A hook is delivered only when the operator **granted** the capability its payload needs; unticking it at consent means you never receive that hook. Several plugins may subscribe to `session.message.before`; they run in load order, a changed payload feeds the next one, and the first `cancel` ends the chain. Changing the message or cancelling the turn takes effect only with `sessions-write` granted; with `sessions-read` alone your answer is ignored and the attempt is audited as denied.

## What the Guard Enforces

Everything not both requested and granted is denied. A denied host call returns an error that starts with `denied:` (the SDKs raise it as `HostError` / `Err`), and every denial (repeats collapsed into one record with a count) plus allowed HTTP requests, programs, SSH and path calls, and session control is written to the plugin's audit log, which the operator sees in Settings. An allowed operation is recorded before it runs; if its record cannot be queued, the call fails with `denied: the audit record could not be queued`. No path grant, program working directory or folder reaches PeckBoard's data directory, whatever the grant says. A host-call input above 4 MiB or a result above 16 MiB is refused. A plugin's stdout / stderr goes to the server log, at most 64 KiB and 256 lines per call and 100 lines per second; the rest is dropped with one "output truncated" line.

At install, PeckBoard checks the component the same way `peck-plugin check` does and refuses it when it imports a function whose capability the manifest does not request or marks `hooks_only`, imports anything outside the contract and the linked WASI interfaces, subscribes to a hook without the capability its payload needs, or lacks an export. There are no sockets: `wasi:sockets` and `wasi:http` are never linked. WASI clocks, random and stdout / stderr (to the log) work; environment, stdin and the filesystem are empty.

### HTTP

`http-request` is the only network access a plugin has. Input `{url, method?, headers?, body?, timeout_secs?}`: `method` is `GET` (default), `HEAD`, `POST`, `PUT`, `PATCH` or `DELETE`; `body` is a string; `timeout_secs` defaults to 30, at most 300. Reply `{status, headers, body, truncated, final_url}`, with the body as UTF-8 text cut at 5 MiB. The URL is checked against the grant after DNS resolution, and the connection goes only to the addresses that passed. **Redirects are not followed**: you receive the `3xx`, and following it is a new request that is checked again. Each plugin may have 8 requests in flight and 32 MiB of response bodies buffered at once; more is refused, not queued. The request is aborted when the plugin call ends.

### Programs

`exec` / `exec-any` input `{command, args?, timeout_secs?, env?, cwd?, folder_id?, files?}` (`timeout_secs` defaults to 120, at most 600); reply `{exit_code, stdout, stderr, stdout_truncated, stderr_truncated, timed_out, sandbox, not_enforced?, not_granted?}`, each stream cut at 1 MiB, secret values masked. `not_granted` lists the program capabilities the manifest requests but the operator left out (`not granted: exec-network (programs cannot open network connections)`), so a failure inside the program can be traced to them.

- **`cwd`**: the working directory, a path inside a granted `paths` prefix (read or read-write; needs capability `paths`). The guard resolves it like a path call and passes the resolved directory on; outside the grant the call is denied (`working directory: …`). `/`, the home directory and its ancestors are refused even when a path grant covers them.
- **`folder_id`** (capability `exec-folders`; not together with `cwd`): a Peckboard folder id (from `projects#list-folders`). That folder becomes the working directory and is added to what the program may read, not to what it may write. Without the capability the call is denied (`folder_id '…' needs capability 'exec-folders', which is not granted`); an unknown id is an error (`unknown folder id '…'`). Use it when a global page or tool runs a program in a folder the user picks at run time, where no fixed `paths` prefix fits. A folder that is `/`, the home directory or an ancestor of it is refused like a `cwd`.
- **`files`**: up to 16 small files for this run only, `{"name": "text"}` or `{"name": {"base64": "…"}}`, each at most 64 KiB, names of 1-64 letters, digits, `-`, `_` or `.`, not starting with `.`. They are written to `<temp>/files/<name>` (directory mode 0700, files 0600) and removed with the temp directory. Write `{{file:NAME}}` in `args` to pass a file's path; an unknown name or an unterminated `{{file:` fails the call. Use this for passwords and API keys: they then never appear in the program's command line (`/proc/<pid>/cmdline`) or environment, e.g. `curl -K {{file:cfg}}` with the headers in `cfg`.
- **Audit**: an allowed run is recorded as `program '<name>', N arguments[, network allowed | network closed][, working directory <dir>][, in folder <dir> (id <id>)][, files: a, b]` (the network note only when `exec-network` is granted); argument values and file contents are never recorded.

A program runs in the plugin exec profile:

- **Environment**: cleared to `PATH`, `HOME`, `TMPDIR` / `TMP` / `TEMP`, `TERM=dumb`, the locale, `TZ`, `USER` / `LOGNAME` and `PECKBOARD_PLUGIN_SANDBOX`. Names from `exec.env` get **only the values your plugin passes in `env`**, never the server's; loader, interpreter, proxy and base names (`LD_*`, `PYTHON*`, `NODE_*`, `GIT_*`, `HTTP_PROXY`, `PATH`, …) are refused. The user's custom variables are added only with `exec-user-env`.
- **Files**: a private temp directory per run, removed afterwards; `HOME` is that directory unless `exec-home-read` or `exec-real-home` is granted (then the real home directory). Writes go only to the temp directory, the caller's folder and granted write paths. Reads go to system directories, the program itself, the caller's folder, granted paths and the folder named by `folder_id`; the whole home directory only with `exec-home-read`, and even then not `~/.ssh` unless a path grant names it. `exec-real-home` changes only `HOME`, not what programs can read: grant it with `paths` reads of the directories under the home your programs need (for example `~/.local/share/orca-slicer`) instead of asking for `exec-home-read`. The working directory is `cwd`, else the folder named by `folder_id`, else the caller's folder, else the temp directory.
- **Refused outright**: running when the caller's folder (or a write grant) is `/`, the home directory or an ancestor of it; `setsid` / `setpgid` (so Python's `start_new_session=True` and shell job control fail with `EPERM`); `ioctl` on devices; network sockets without `exec-network`, or for a program that `exec.network_programs` does not name (or the operator left out of it).
- **Lifetime**: the program's whole process group is killed when it exits, times out, or the plugin call ends.

Enforcement depends on the platform: it uses Landlock and a seccomp filter on Linux, the reply's `not_enforced` lists the parts this system cannot enforce, and where no sandbox exists programs are refused unless the operator allows the plugin to run unsandboxed. The operator's view is on the [Plugins]({{ "/plugins.html" | relative_url }}) page.

### Your Own Network Grant

`scope#granted-network` (TypeScript `networkGrant()`, Rust `host::network_grant()`; legacy name `granted_network`) returns what the operator granted this plugin for the network, read-only and without a capability. It reveals nothing beyond the caller's own grant. The input is ignored; the reply:

```json
{
  "http": true,
  "hosts": ["127.0.0.1:7781"],
  "origins": ["http://127.0.0.1:7781", "http://192.168.1.50:7125"],
  "loopback": true,
  "lan": true,
  "exec_network": true,
  "network_programs": ["curl"],
  "all_programs_network": false
}
```

- `http`: capability `http` is granted.
- `hosts`: the granted host patterns (the request's `network.hosts` minus what the operator unticked).
- `origins`: the current value of each **granted** `origin_settings` setting and every entry of each **granted** `origin_list_settings` setting, as `scheme://host:port`, in grant order, without duplicates; entries that are not http(s) origins are left out, as `http-request` ignores them. A setting the operator left out of the grant contributes nothing, whatever it holds.
- `loopback`, `lan`: the granted address classes.
- `exec_network`: capability `exec-network` is granted. `network_programs`: the granted programs that may open connections (the granted `exec` programs; with `exec.any` granted, also the granted `exec.network_programs`). `all_programs_network`: every program may (the manifest names no `exec.network_programs`).
- A plugin without a grant gets empty lists and `false` everywhere.

The guard answers it itself (the host never sees the call) and does not audit it. The TypeScript build imports it only when the code uses `networkGrant()` or names `granted_network`, like every other function. Use it when a program with network access, which the guard does not see, must reach only what `http-request` may reach: check the program's target against `origins` and `hosts` (and the address classes) before running it, and refuse otherwise. Print Farm does this before every `curl` run, so a printer address the operator left out of the grant is refused even while the setting still lists it:

```ts
import { networkGrant } from "peckboard-plugin-sdk";

const g = networkGrant();
const u = new URL(url);
// The reply's form: scheme://host:port, default port filled in.
const origin = `${u.protocol}//${u.hostname}:${u.port || (u.protocol === "https:" ? 443 : 80)}`;
if (!g.origins.includes(origin))
  throw new Error(`${origin} is not in this plugin's grant (program not run)`);
```

The example checks `origins` only; a plugin whose manifest names `network.hosts` matches those patterns too (Print Farm's `src/origins.ts` has a matcher). A PeckBoard older than this function refuses a component that imports it at install (unknown contract function), so the plugin never runs without it; if the call fails anyway, refuse to run the program.

## Instances, Deadlines and Memory

```mermaid
graph LR
  Call[Hook call] --> Pool{Free instance?}
  Pool -->|yes| I[Instance: one call at a time]
  Pool -->|no, pool below concurrency| N[New instance, setup runs once]
  Pool -->|no, pool full| W[Wait until the deadline, then plugin busy]
  N --> I
```

An instance handles one call at a time; PeckBoard keeps a pool of up to `concurrency` instances (the operator may lower it). **Instances share no memory**: a module-level variable lives in one instance only, so keep shared state in the `store`, and use `store-put-if-absent` (`{collection, key, data, ttl_secs?}` → `{acquired}`) as a lease when two calls must not do the same work. `setup` runs once per instance. An instance that traps, exits or passes its deadline is discarded and replaced; an error returned from `handle` keeps it. Idle instances above one are dropped after five minutes.

Each call has `deadline_secs`; at the deadline the guest is stopped and any host operation in progress (HTTP, program, SSH) is cancelled. `memory_mib` caps each instance across all its memories; an allocation beyond it fails.

Background work runs through `schedules`: each fires hook `schedule.fire` with `{name}` every `every_secs`. A firing is skipped while the same schedule is still running or no instance is free, and schedules use at most `concurrency` minus one instances (one when the pool is 1). `timer.tick` arrives about every 30 seconds to every subscriber.

## Randomness and Globals

Every instance gets its own random values: Rust through `getrandom`, TypeScript through `crypto.getRandomValues`, `crypto.randomUUID` and `Math.random`. Use `crypto.randomUUID()` for identifiers; `Math.random` is not cryptographic.

**Run nothing random and call no host function at module top level in TypeScript.** Top-level code runs once at build time and its result is stored in the component (a snapshot), so it would repeat in every instance. Under QuickJS `crypto.*` throws there; StarlingMonkey fails the build. Do that work in `setup` or `handle`.

## TypeScript Engines

`peck-plugin-build` compiles the same entry with one of two JavaScript engines:

| Backend             | SDK fixture component | Web API                                                                                                                                                                                                                                                                                                                                                  |
| ------------------- | --------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `quickjs` (default) | 1.58 MB               | ES2023, plus from the SDK: `console` (to the PeckBoard log), `crypto.getRandomValues`, `crypto.randomUUID`, a per-instance `Math.random`, and `URL` / `URLSearchParams` when your code names them. `TextEncoder` / `TextDecoder` are added by jco when named. No `structuredClone`, `crypto.subtle`, `fetch` / `Headers` / `Blob`, `setTimeout`, `Intl`. |
| `starlingmonkey`    | 12.13 MB              | SpiderMonkey with most of the Web API (`structuredClone`, `crypto`, `TextEncoder`, `URL`, …); no `Intl`. Needs more memory per instance.                                                                                                                                                                                                                 |

Sizes are the SDK test fixture without `URL` (measured when QuickJS became the default). Choose the engine with `peck-plugin-build --backend starlingmonkey`, or for every build with `"peckPlugin": { "backend": "starlingmonkey" }` in `package.json` (the flag wins), or with the CI input `backend`. Switch only when you need an API QuickJS lacks, or import a polyfill instead.

`URL` / `URLSearchParams` cost about 4 MB per QuickJS component. The build includes them only when your bundle names them (`new URL(…)`, `globalThis.URL`); a lookup it cannot see, such as `globalThis["U" + "RL"]`, finds nothing until you name the global once (`void URL;`). The `rc.2` tarball still includes them in every QuickJS component; SDK sources after `rc.2` include them on demand.

## Size

There is no hard limit: neither `peck-plugin check` nor PeckBoard refuses a component for its size, though the registry download is capped at 64 MiB. Keep TypeScript components well under 15 MB and write down why when one is above 8 MB. Size costs load time and memory per instance: a 20 MB StarlingMonkey build of a real plugin could not serve its page within 128 MiB, the QuickJS build of the same code could.

A large string embedded in a QuickJS component costs about four times its length (the source, the string and the parser's buffers all end up in the snapshot). Ship a large page asset compressed and inflate it on first request — `project-planner` serves mermaid that way — or serve a large browser library as a static asset from the plugin's own route.

## What a Plugin Page May Load

A page your plugin serves is shown in a sandboxed iframe: `sandbox="allow-scripts allow-forms allow-downloads"`, plus `allow-popups` only with `ui.popups`. Without `allow-same-origin` the page has an opaque origin and no access to PeckBoard's storage or login. The same sandbox comes with every response as a CSP directive, so a page opened directly in a browser tab is just as isolated.

PeckBoard appends this Content-Security-Policy to every `/plugin-api/*` and `/api/plugin-ui/*` response, including error responses:

```text
connect-src 'self' <ui.connect origins>; default-src 'self' data: blob:;
script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline';
img-src 'self' data: blob:; media-src 'self' data: blob:; font-src 'self' data:; frame-src 'self';
form-action 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'self';
sandbox allow-scripts allow-forms allow-downloads[ allow-popups]
```

Inline scripts and styles work; scripts, styles, fonts and anything else from another origin (a CDN) do not, and neither does `eval` / `new Function` (WebAssembly compiles). Ship what your page needs from your own routes. Your page's own policy, if it sends one, applies too; browsers enforce both. Images, fonts and media come from your own routes or `data:` / `blob:` URLs, and `fetch` reaches only PeckBoard and the `ui.connect` origins.

The policy limits what a page loads and fetches; it does not stop a page from navigating its own frame (or, with `ui.popups`, a new window) to another site, which can carry data in the address. The consent screen says so, and the host frame stops answering a frame that has left your page: it answers only messages from your page's own frame with the sandbox's opaque origin (`"null"`), and after the frame loads a second document (a navigation, or your page reloading itself) it answers nothing until Peckboard opens the page again. Route inside your page with `location.hash`, never by loading another document into the frame.

To read the user's data, the page asks the host frame over `postMessage` instead of holding a token:

```js
parent.postMessage(
  {
    type: "plugin-ui-fetch",
    requestId: 1,
    method: "GET",
    path: "/api/plugin-ui/hello-notes/notes",
  },
  "*",
);
// reply: { type: "plugin-ui-fetch-result", requestId: 1, status, body }
```

The host frame accepts only paths under `/api/plugin-ui/<your id>/` and the methods `GET`, `POST`, `PUT`, `PATCH`, `DELETE`. On project and session pages it adds `x-peckboard-session-id`, `x-peckboard-project-id` or `x-peckboard-folder-id`, and the authed call runs in that folder.

## The `peck-plugin` Tool

```text
peck-plugin pack <COMPONENT> <MANIFEST> -o <OUT>   embed the manifest, then check; writes nothing when a check fails
peck-plugin check <FILE> [--repo <REPO>]           static checks, exit 1 on any problem
peck-plugin inspect <FILE> [--json]                manifest, imports, exports, size and SHA-256
peck-plugin wit <MANIFEST> -o <OUT> [--functions <names>]   the contract narrowed to the manifest (used by the TypeScript build)
peck-plugin imports <MANIFEST>                     every contract function with its status under the manifest, as JSON
```

`check` validates the component, the manifest and its rules, the imports against the requested capabilities (and `hooks_only`), and the three exports, then prints a second line with the contract functions the component imports (`imports: store#store-put, http#http-request, log#log`, or `imports: none`). `--repo <dir>` also refuses a local `path` / `file:` SDK dependency in `Cargo.toml`, `.cargo/config.toml` or `package.json`. Neither runs the component.

`wit` without `--functions` imports every function of each requested capability except `hooks_only` ones; `--functions` takes comma-separated legacy names (`store_put`, `peckboard_` prefix accepted) or `interface#function` names and refuses unknown, unrequested and hooks-only names. `imports` prints each contract function (`module`, `interface`, `function`, `js`, `legacy`, `capability`) with `status` `allowed`, `not-requested` or `hooks-only`; the TypeScript build reads it.

`peck-plugin pack` with a manifest that breaks rules prints every problem:

```text
manifest is invalid: hook 'card.step.after' needs capability 'cards', which is not requested; schedule 'a' every_secs 2 is below 5; settings are declared but capability 'settings' is not requested; origin setting 'u' cannot be secret
```

and a component calling more than the manifest requests:

```text
  - import 'peckboard:plugin/http@1.0.0#http-request' needs capability 'http', which the manifest does not request
```

<details markdown="1">
<summary>Example: <code>peck-plugin inspect</code> on the Rust SDK fixture</summary>

```text
file:    peckboard-plugin-runtime/fixtures/sdk-rust.wasm
size:    147696 bytes
sha256:  7221104080f9a7b10f63b31b66867c0a67d732a6f705ae61fd84851f7dedba23
plugin:  sdk-rust-fixture 0.1.0 (SDK Rust Fixture)
capabilities: store, http
hooks:   mcp.tool.invoke
limits:  concurrency 2, memory 32 MiB, deadline 15 s
manifest:
{ … the manifest with every default filled in … }
imports:
  peckboard:plugin/store@1.0.0: store-put, store-get
  peckboard:plugin/http@1.0.0: http-request
  peckboard:plugin/log@1.0.0: log
  wasi:io/poll@0.2.9: [method]pollable.block, poll
  wasi:random/random@0.2.9: get-random-u64
  …
exports: setup, handle, shutdown
```

</details>

## Testing

Unit tests run outside a component with fake host functions: `host::mock::set` in Rust, `setHostFunctionsForTesting` in TypeScript. Include one test where a host call throws a `denied: …` error, the way a narrower grant would.

With a PeckBoard checkout you can run the component against a stub host: `cargo run --manifest-path peckboard-plugin-runtime/Cargo.toml --example load -- dist/<id>.wasm` instantiates it and runs `setup` (prints `loaded`), and `--example call -- dist/<id>.wasm <hook> '<payload-json>'…` delivers payloads and prints `ok <result>` or `err <error>`.

### Smoke Scenarios

`scripts/plugin-smoke.mjs` (Node 20, no dependencies) boots a scratch PeckBoard on a temporary data dir and random port, installs your component from its own local registry, grants it, writes settings, runs the scenario's steps against it, and stops only the server it started:

```sh
node scripts/plugin-smoke.mjs <peckboard binary> dist/hello-notes.wasm scripts/plugin-smoke/hello-notes.json
```

```json
{
  "plugin": "hello-notes",
  "settings": { "webhook_url": "https://example.com/hook" },
  "steps": [
    {
      "name": "add a note",
      "mcp": { "tool": "note_add", "arguments": { "key": "a", "text": "hi" } },
      "expect": { "json": { "saved": "a" } }
    },
    {
      "name": "page",
      "http": {
        "method": "GET",
        "path": "/plugin-api/v1/hello-notes",
        "auth": false
      },
      "expect": {
        "status": 200,
        "headers": {
          "content-security-policy": { "$regex": "connect-src 'self'" }
        }
      }
    },
    {
      "name": "notes listed",
      "http": { "method": "GET", "path": "/api/plugin-ui/hello-notes/notes" },
      "expect": { "status": 200, "body": { "$contains": { "key": "a" } } }
    }
  ]
}
```

With no `grant` key the harness grants everything the manifest requests; a `grant` narrows it, which is how a scenario proves a denial (see `echo.json`). Scenarios for every ported plugin are in [`scripts/plugin-smoke/`](https://github.com/PeckBoard/peckboard/tree/main/scripts/plugin-smoke).

<details markdown="1">
<summary>Scenario reference</summary>

Top-level keys: `plugin` (the manifest id; must match the component), `component` (informational), `embedded` (`true` for a plugin built into the binary: no download, no grant), `grant` (a grant: `capabilities`, `network {hosts, origin_settings, loopback, lan}`, `exec_programs`, `paths [{prefix, mode}]`, `ssh_hosts`, `secrets`, `concurrency`, `allow_unsandboxed`; omitted = everything requested), `settings` (`{key: value}`), `fixture` (path of an ES module exporting `start()` → `{url, requests, close(), vars?}`, a local stand-in for the service your plugin talks to), `steps`.

Each step has a `name` and one of:

| Step       | Shape                                                                      | Actual value                                                      |
| ---------- | -------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| `mcp`      | `{tool, arguments}` or `{method: "tools/list"}`                            | the JSON-RPC `result`, plus `json` when `content[0].text` is JSON |
| `http`     | `{method, path, body?, headers?, auth = true}`                             | `{status, headers, body}`                                         |
| `audit`    | `{plugin?, expect, timeout_ms = 5000}`                                     | the plugin's audit `entries`                                      |
| `sink`     | `{expect, timeout_ms = 10000}`                                             | requests the harness received under `${SINK}`                     |
| `fixture`  | `{expect, timeout_ms = 10000}`                                             | requests the fixture received                                     |
| `parallel` | `{calls: [{mcp} \| {http}, …], repeat?, ok?, error?, min_ok?, min_error?}` | `{bursts, ok, error, last}`                                       |

Per step: `expect` (deep subset; arrays by position; `{"$contains": m}`, `{"$regex": "re"}`, `{"$exists": true}`, `{"$length": n}`), `expect_error: true`, `save: {NAME: "dotted.path"}`, and on `mcp` / `http` steps `until: {timeout_ms}` to repeat until `expect` matches. Strings may use `${BASE}`, `${REGISTRY}`, `${SINK}`, `${FIXTURE}`, `${FOLDER_ID}`, `${WORK_DIR}`, `${SESSION_ID}`, `${PLUGIN}`, names a fixture returns in `vars`, and saved names. `PLUGIN_SMOKE_KEEP=1` keeps the scratch directory and `server.log`.

Plugin schedules do not run on the scratch server (it starts with `PECKBOARD_NO_RESUME=1`), so a smoke scenario cannot observe `schedule.fire`.

</details>

## Building in CI

The reusable workflow `PeckBoard/peckboard/.github/workflows/build-plugin.yml` builds, packs, checks and inspects the component, uploads `<id>.wasm` and `<id>.wasm.sha256` as an artifact named after the plugin, and on a tag creates a GitHub release with both files. A plugin's `.github/workflows/release.yml` pins the workflow by commit (the comment names the tag) and passes both the SDK tag and the commit that tag points at:

```yaml
name: Release
on:
  push:
    branches: [main]
    tags: ["v*"]
  workflow_dispatch:
permissions:
  contents: write # only the release job uses it, on a tag
jobs:
  build:
    uses: PeckBoard/peckboard/.github/workflows/build-plugin.yml@<commit> # plugin-sdk-v1.0.0-rc.N
    with:
      sdk-tag: plugin-sdk-v1.0.0-rc.N
      sdk-commit: <commit> # the full 40-character SHA the tag points at
      language: typescript # or rust
      # backend: starlingmonkey   # TypeScript only
```

| Input               | Default         | Meaning                                                                         |
| ------------------- | --------------- | ------------------------------------------------------------------------------- |
| `sdk-tag`           | required        | The SDK tag the plugin depends on.                                              |
| `sdk-commit`        | required        | The commit `sdk-tag` must point at; `peck-plugin` is installed from it.         |
| `language`          | required        | `rust` or `typescript`.                                                         |
| `working-directory` | `.`             | The plugin's directory in the repository.                                       |
| `manifest`          | `manifest.json` | Relative to `working-directory`.                                                |
| `ts-entry`          | `src/index.ts`  | TypeScript entry module.                                                        |
| `backend`           | empty           | `quickjs` or `starlingmonkey`; empty uses `package.json`, else the SDK default. |
| `node-version`      | `22`            | Node.js for TypeScript builds.                                                  |

The workflow fails when `sdk-tag` no longer points at `sdk-commit` (a moved tag), when `Cargo.toml` does not depend on the SDK with `tag = "<sdk-tag>"` (or `package.json` does not use the tarball URL containing `/<sdk-tag>/`), and when the manifest id does not match `^[a-z0-9][a-z0-9-]*$` or its version is not semantic. On a tag it fails unless the tag is `v<manifest version>`. Rust builds use `cargo build --locked`, TypeScript builds `npm ci --ignore-scripts` (no dependency install script runs), so commit the lock file. Building runs with a read-only token; only the separate release job, which runs no build tool, holds `contents: write`. The tag appears twice in `release.yml` and once in `Cargo.toml` or `package.json` (and its lock file), the commit twice in `release.yml`; bump all together.

## Publishing

A registry is a static JSON file, `registry-v2.json`, with `"schema_version": 2`. PeckBoard installs plugins only from v2 files; an `owner/repo` entered in Settings → Plugin Registry resolves to `https://raw.githubusercontent.com/<owner>/<repo>/main/registry-v2.json`. Each plugin is one entry:

```json
{
  "schema_version": 2,
  "plugins": [
    {
      "id": "hello-notes",
      "name": "Hello Notes",
      "description": "Keeps short notes and shows them on a page.",
      "author": "you",
      "homepage": "https://github.com/you/hello-notes",
      "version": "1.0.0",
      "url": "https://github.com/you/hello-notes/releases/download/v1.0.0/hello-notes.wasm",
      "sha256": "<contents of hello-notes.wasm.sha256>",
      "min_peckboard": "<oldest PeckBoard version you support>",
      "capabilities": ["store", "settings", "http", "user-authority"],
      "hooks": ["mcp.tool.invoke", "http.request.before"],
      "tags": ["notes"],
      "category": "dev-tools",
      "stability": "experimental"
    }
  ]
}
```

`id`, `name`, `description`, `author`, `version`, `url` and `sha256` are required. `capabilities` and `hooks` are advisory, shown before download; what the operator grants comes from the manifest inside the verified component. Send `capabilities`, not the old `permissions`, and never both. `min_peckboard` refuses the install on older PeckBoard versions. `stability: "experimental"` shows an "Experimental" badge; any other value reads as stable.

PeckBoard compares an update's manifest with the manifest of the version the operator last decided on (request against request, not against the grant). An update whose request adds nothing keeps running under the current grant, narrowed to what it still requests; what the operator left unticked stays unticked. An update that adds any item waits until the operator accepts the difference: a capability (or one that is no longer `hooks_only`), a network host, origin setting, `loopback` or `lan`, a program, an `exec.env` name, a network program, a path or a wider mode, an SSH host, a secret, a public or authed route, a hook, a schedule or a shorter interval, a `ui.connect` origin, `ui.popups`, or a higher `concurrency`, `deadline_secs` or `memory_mib`. Dropping `exec.network_programs` while keeping `exec-network` counts as an addition (every program could then connect). A grant holding a broad item never carries over: such an update always waits for the operator. Keep updates that need no new access free of new requests, and say in your release notes what a new item is for.

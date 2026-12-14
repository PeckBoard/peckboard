# Port Notes: `api`

Card B1. Repository `.wt-plugin-runtime/peck-plugins/api` (GitHub `PeckBoard/api-plugin`), branch `component-port`, base `932a91e` (`PORT-BASES.md`), port commit `03c2f2d`. Version 0.2.3 → 1.0.0. Rust, `wasm32-wasip2`, SDK tag `plugin-sdk-v1.0.0-rc.2` (no SDK fix).

## Manifest

| Field           | Value                                                                                          | Why                                                                                                                                                                                                              |
| --------------- | ---------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`  | `settings`, `secrets`, `cards`, `projects`                                                     | Inventory §3.3: `list_projects` → `projects`; `list_cards`, `create_card` → `cards`; `get/set_plugin_setting` → `settings`. `secrets` is new, see below. `http.request.before` needs no capability               |
| `secrets`       | `bootstrap_admin_key`                                                                          | The break-glass key moved from `config.json` to a secret setting (below)                                                                                                                                         |
| `settings`      | `managed_keys` (`text`, `plugin_writable`, `hidden`); `bootstrap_admin_key` (`string`, secret) | `managed_keys` is the existing key-store id (stored data kept, read unchanged). It is the only setting the plugin writes; `hidden` keeps the JSON array out of the Settings form. The card requires exactly this |
| `network`       | none                                                                                           | Inventory §3.5: no outbound calls                                                                                                                                                                                |
| `hooks`         | `http.request.before`                                                                          | Unchanged                                                                                                                                                                                                        |
| `routes.public` | the 12 old `ROUTES` entries as `{method, path}`                                                | Unchanged patterns, including `DELETE /plugin-api/v1/keys/:id` and `OPTIONS /plugin-api/v1/*rest`; core matches them with `match_http_route`                                                                     |
| `ui.items`      | `{kind: "panel", id: "api-keys", title: "API Keys", path: "/plugin-api/v1/admin"}`             | The old `ui_panels` entry plus `kind` (the A3 convention); core lists it in `ui_panels` (smoke checks it)                                                                                                        |
| `concurrency`   | 1                                                                                              | Today's value (default; the old manifest set none)                                                                                                                                                               |
| `deadline_secs` | 15 (default)                                                                                   | Today's default; every call is a few setting reads and at most one card call                                                                                                                                     |

Imports (`inspect`): `settings` get/set, `cards` list/create, `projects` list-projects, `log`, plus WASI `random` (key secrets, `getrandom` 0.4) and `clocks` (key `created`, `std::time::SystemTime`) from the standard `wasm32-wasip2` target. The `load` example instantiates it.

## What the Inventory Did Not Predict

- **`secrets` for `bootstrap_admin_key`.** The old plugin read its break-glass admin key (and seed `keys`) from `config.json` via `init`. Components get no config (plan "Guest contract"), and without a bootstrap key a fresh install cannot mint its first key: every `/keys` call needs an admin key. The key therefore became a secret setting with the same id the config used, set by an operator in Settings. If the operator does not grant the secret, the plugin logs a warning and ignores it; managed keys keep working.

## Deviations From Old Behaviour (Release Notes)

- `plugins.api.config.bootstrap_admin_key` → Settings → Plugins → api → `bootstrap_admin_key` (secret).
- `plugins.api.config.keys` no longer seeds the key store. An install that ran 0.x already has `managed_keys` (seeded on its first authenticated request) and keeps it. A new install starts empty and mints keys with the bootstrap key.
- `GET /health`: `keys` is the managed count (0 before the store is written, not the config seed count); `seeded` means "the store has been written".
- A host function the operator did not grant answers `500 {"error": "host error: denied: …"}` (same mapping as any host error before).
- Module doc, README and CI (`build.yml`: fmt, clippy native + wasm32-wasip2, `cargo test`) rewritten for the component; `release.yml` replaced by the SDK template.

## State Audit

Removed: `static CONFIG: Mutex<Option<ApiConfig>>` (the parsed `config.json` block; gone with `init`). No module-level mutable state left. Shared state is the `managed_keys` setting: key create / revoke is a read-modify-write of that one setting, safe only with one instance, so `concurrency` stays 1. Raising it would need the store with a lease (`store_put_if_absent`) around the read-modify-write, which is not done.

## Tests

The crate had no native tests (Extism imports did not link off-wasm). New `src/tests.rs`, 10 tests through `host::mock`: health is public and writes nothing; the bootstrap key mints a scoped key stored only as its SHA-256 (plaintext never stored, `created` from the clock); read key → projects 200, write 403, keys 403; cards listed / created (201), missing project 404, missing title 400; a denied `create-card` is a 500 naming the denial; an ungranted bootstrap secret is logged and 0.x key-store data still authenticates; keys listed masked (no hash) and revoked; preflight, page and assets need no key; other hooks skip; manifest checks (capabilities, `managed_keys` writable + hidden, secret bootstrap key, panel); every declared route is dispatched. Clippy (native and wasm32-wasip2, `-D warnings`) clean.

## Smoke

`scripts/plugin-smoke/api.json` (no fixture: no outbound calls): **ok, 24 steps**. Covers the panel in `ui_panels`, public health, 401 without a key, the operator's bootstrap key (secret setting) minting a managed key (plugin write to `managed_keys`), health counting it, projects listed (`projects`), a card created via `X-API-Key` and listed (`cards`), 403 for keys management without `admin`, the admin page carrying core's plugin-page CSP, CORS preflight, then a narrowed grant without `cards`: card creation is **denied** (500 naming the denial) and audited (`capability: cards`), and the bootstrap key revokes the managed key (401 afterwards).

No core gap found.

## Not Done Here

- `docs/plugins/api.md` (core docs) does not mention the bootstrap key setting: C2.
- The web e2e test `plugin-api-keys-management` uses its own stub, not this component; unchanged.

## Lines Changed

`git -C peck-plugins/api diff --shortstat 932a91e 03c2f2d -- . ':(exclude)Cargo.lock'`: 9 files, +708 / −592 (new `manifest.json` 54, `src/tests.rs` 372; `src/lib.rs` 1348 → 1178; README rewritten).

## B8: Narrowed Permissions (Version 1.0.1)

- **Narrowed.** `GET /plugin-api/v1/health` (public, no auth) answers a plain `{"status": "ok", "plugin": "api", "version": "1.0.1"}` (`src/lib.rs` `health`). It no longer reports `keys` (how many managed keys exist) or `seeded` (whether the key store was ever written: the same disclosure, one bit), and makes no host call. Release note in `README.md` (Install). Manifest capabilities unchanged: `settings`, `secrets` (`bootstrap_admin_key`), `cards`, `projects`; Rust already imported only the functions it calls.
- **imports before / after** (unchanged): `settings#get-plugin-setting, settings#set-plugin-setting, cards#list-cards, cards#create-card, projects#list-projects, log#log`.
- **Component**: 245,977 → 245,490 B. `peck-plugin pack` of `peckboard_api_plugin.wasm`, `check` ok, `load` → `loaded`. `Cargo.lock`: only the package version; the local-override `source` change restored.
- **Tests**: 10 (`health_is_public_and_touches_no_setting` asserts the exact body and no host call; the key-minting test asserts `/health` has neither `keys` nor `seeded` after a key exists).
- **Smoke** (`scripts/plugin-smoke/api.json`): ok, 24 PASS lines. The two `/health` steps now expect `keys` and `seeded` absent (`$exists: false`), before and after a key is minted; the DENIED step (card creation without `cards`) unchanged.

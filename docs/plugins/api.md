---
title: Public API
parent: Plugins
nav_order: 10
---

# Public API

The Public API plugin exposes an API-key-authenticated REST surface under `/plugin-api/v1/` so external clients — a webhook, a script, another tool — can read projects and cards and create cards without a PeckBoard login. Keys are managed from an **API Keys** page in the user menu; each secret is shown exactly once at creation.

![The API Keys panel: existing keys with masked values and scopes, and the create form]({{ "/assets/screenshots/plugins/api-keys.png" | relative_url }})

Every request authenticates with `Authorization: Bearer <key>` (or `X-API-Key: <key>`). Keys carry a scope — `read`, `write`, or `admin` — and an admin key can manage keys over the API itself (`GET/POST /plugin-api/v1/keys`, `DELETE /plugin-api/v1/keys/:id`). The data routes are `GET /plugin-api/v1/projects`, `GET /plugin-api/v1/cards`, and `POST /plugin-api/v1/cards`; `GET /plugin-api/v1/health` needs no key and answers only `{"status": "ok", "plugin": "api", "version": "…"}` — since version 1.0.1 it no longer tells an unauthenticated caller how many keys exist or whether any was ever created. A revoked key fails immediately.

A fresh install has no keys, so the first one is minted with the **Bootstrap admin key** setting (Settings → Plugins → Public API, stored as a secret): set it, paste it on the API Keys page to create managed keys, then clear it. It replaces the `bootstrap_admin_key` that older versions read from `config.json`; `config.json` is no longer read, and its `keys` list no longer seeds the key store. Keys an earlier version already created keep working.

One security note worth knowing: the `/plugin-api/*` prefix sits outside PeckBoard's own login and CSRF protection by design — the plugin's key check is the only gate on that surface. Treat keys like passwords, scope them as narrowly as the caller allows, and revoke keys you no longer use.

<details markdown="1">
<summary>Hooks and capabilities</summary>

The plugin serves the whole surface through the `http.request.before` hook and contributes no MCP tools — it is for callers _outside_ PeckBoard; sessions already have the full toolset. At install it asks for its own settings, the bootstrap key secret, cards (to list and create them), and projects (to list them); it makes no outbound network calls. If you grant it without cards, card requests answer `500` naming the denied call. If you do not grant the secret, the bootstrap key is ignored and managed keys keep working.

</details>

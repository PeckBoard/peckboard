# Skills Hub API

The contract between PeckBoard and `skills.peckboard.com`. Every skill and
every fork is a bare git repo on the hub; git is never exposed directly.
All reads are public. All writes are signed by the caller's install key
(Ed25519, the box identity key).

## Identity and Signing

- `public_key`: standard base64 of the 32-byte Ed25519 public key.
- `GET /api/challenge?public_key=<key>` → `{nonce, expires_in, pow_difficulty}`.
  Nonces are single-use. `pow_difficulty` is non-zero only for a key the hub
  has never seen.
- Proof of work (only when `pow_difficulty > 0`): `pow` is any string such
  that `sha256(nonce + pow)` has at least `pow_difficulty` leading zero bits
  (`nonce` exactly as received).

### `POST /api/publish` and `POST /api/yank` (Unchanged)

As already implemented: JSON body with `public_key`, `nonce`, `pow?`,
`signature`; publish signs `"peckboard-skills-publish-v1\n" + nonce + "\n" +
hex(sha256(skill_md))`, yank signs `"peckboard-skills-yank-v1\n" + nonce +
"\n" + name + "@" + version`.

Publishing to a fork: the SKILL.md frontmatter `name` is the fork name
(`<name>@<handle>`); only the fork's owner may publish to it.

### Every Other Write: Signed Headers

| Header             | Value                        |
| ------------------ | ---------------------------- |
| `X-Peck-Key`       | `public_key`                 |
| `X-Peck-Nonce`     | nonce from `/api/challenge`  |
| `X-Peck-Pow`       | proof of work, when required |
| `X-Peck-Signature` | base64 Ed25519 signature     |

Signed message (UTF-8): `"peckboard-skills-request-v1\n" + METHOD + "\n" +
PATH + "\n" + nonce + "\n" + hex(sha256(raw request body))`, where `PATH`
is the request path without the query string and the body is `""` when
empty.

## Errors

JSON `{error, code, findings?}`, `error` in plain words. Codes:
`bad_request` 400, `invalid_preset` 400, `unsupported_kind` 400,
`bad_signature` 401, `nonce_invalid` 401, `pow_required` 403,
`banned` 403, `not_owner` 403, `not_found` 404, `name_taken` 409,
`version_exists` 409, `kind_mismatch` 409, `handle_taken` 409,
`already_forked` 409, `not_mergeable` 409, `too_large` 413,
`content_findings` 422, `rate_limited` 429 (assistant-preset codes:
see Assistant Presets).

## Handles

- `POST /api/handle` (signed) `{handle}` → `{handle}`. `[a-z0-9-]{2,32}`,
  unique. A key without a chosen handle gets `k-` + the first 8 hex of
  `sha256(public_key bytes)`.
- `GET /api/publishers/<public_key>` → `{public_key, handle}`.

## Reads (Public)

- `GET /index.json`, `GET /skills/<name>/<version>/SKILL.md`,
  `GET /groups/<slug>.json`: unchanged. Forks are **not** top-level
  entries in `index.json`; each skill entry gains `forks: <count>`.
  Assistant presets are never listed or served here (see Assistant
  Presets).
  `/skills/<fork>/<version>/SKILL.md` serves fork versions.
- `GET /api/skills/<name>` → `{name, owner_handle, owner_key, parent?
(fork's original), latest, versions, description, tags, groups}`
  (works for skills and forks).
- `GET /api/skills/<name>/history` → `[{commit, parents, author_key,
author_handle, message, at, tag?}]`, newest first.
- `GET /api/skills/<name>/forks` → `[{fork, owner_handle, owner_key,
latest, ahead, behind}]`.
- `GET /api/skills/<name>/diff?from=<rev>&to=<rev>` → `{from, to, diff}`.
  `rev` = a commit id, a version (`1.2.0`), or `main`. `diff` is a unified
  diff of SKILL.md.

## Forks (Signed)

- `POST /api/fork` `{name}` → 201 `{fork, url}`. One fork per key per skill
  (`already_forked`). A fork can't be forked.
- `POST /api/forks/<fork>/sync` → `{status}`, one of `up_to_date`,
  `fast_forward`, `merged`, `conflict` (nothing changed on conflict).
  Owner only.

## Merge Requests

- `POST /api/merge-requests` (signed, fork owner) `{fork, title,
description}` → 201 `<MergeRequest>`. At most one open MR per fork.
- `GET /api/merge-requests?target=<name>&state=open|merged|closed|all` and
  `GET /api/merge-requests?key=<public_key>&role=owner|author&state=…`
  (`owner` = MRs into skills this key owns; `author` = MRs this key
  opened) → `[<MergeRequest> without diff and comments]`.
- `GET /api/merge-requests/<id>` → `<MergeRequest>`.
- `POST /api/merge-requests/<id>/comments` (signed, target owner or MR
  author) `{body}` → 201 `{id, author_handle, author_key, body, at}`.
- `POST /api/merge-requests/<id>/merge` (signed, target owner)
  `{publish: bool, bump?: "patch"|"minor"|"major", version?: string}` →
  `<MergeRequest>` with `state: "merged"`, `merged_commit`, and
  `merged_version` when `publish`. When publishing, the merged SKILL.md's
  frontmatter `name` is rewritten to the target's name and `version` to the
  new version, and the content check runs before the tag is made
  (`content_findings`). `not_mergeable` when it no longer merges cleanly.
- `POST /api/merge-requests/<id>/close` (signed, target owner or MR author)
  → `<MergeRequest>` with `state: "closed"`.

`<MergeRequest>`:

```json
{
  "id": 12,
  "target": "pr-review",
  "fork": "pr-review@alice",
  "title": "...",
  "description": "...",
  "state": "open",
  "author_key": "...",
  "author_handle": "alice",
  "target_owner_key": "...",
  "base_commit": "...",
  "head_commit": "...",
  "mergeable": true,
  "diff": "unified diff (detail only)",
  "comments": [
    {
      "id": 1,
      "author_handle": "...",
      "author_key": "...",
      "body": "...",
      "at": "..."
    }
  ],
  "created_at": "...",
  "updated_at": "...",
  "merged_commit": null,
  "merged_version": null
}
```

New commits published to the fork update an open MR's `head_commit`,
`diff` and `mergeable` automatically.

## Assistant Presets

An assistant preset is a ready-made voice-assistant job. It is published,
yanked, taken down and banned exactly like a skill (same signing, PoW,
rate limit, content guard and git storage) but is listed and served
apart, so an install that predates kinds never takes one for a skill.

- **Publishing**: `POST /api/publish` with a document whose frontmatter has
  `kind: assistant`. Its body is a preset: a frontmatter block (`title`,
  `assistant_name`, `color` as `#rrggbb`) followed by the job text. The
  hub runs `validate_preset` from `peckboard-skill-format` on it
  (`invalid_preset` 400 with the reason). A preset can't have a fork name
  (`name@handle`) or `groups` (`bad_request` 400). The content guard runs
  over the whole document, the title and job included. The response `url`
  is the `ASSISTANT.md` route below.
- **Kind is fixed per name** at its first publish: publishing a skill under
  a preset's name, or the reverse, is `kind_mismatch` 409.
- `GET /assistants/index.json`: the `/index.json` shape (`schema`,
  `generated_at`, `skills`, `groups` — always `[]`), listing only presets,
  with yanked / taken-down versions left out as in the skill index. Each
  entry adds, from the newest listed version:

  ```json
  {
    "name": "project-manager",
    "description": "…",
    "tags": ["work"],
    "groups": [],
    "versions": ["1.0.0"],
    "latest": "1.0.0",
    "forks": 0,
    "title": "Project Manager",
    "assistant_name": "Pam",
    "color": "#22c55e",
    "author": "<publisher handle>"
  }
  ```

- `GET /assistants/<name>/<version>/ASSISTANT.md`: the stored document,
  cached like `SKILL.md`. 404 for a skill's name.
- **Never in the skill catalog**: `/index.json` and `/groups/<slug>.json`
  never list a preset, and `/skills/<name>/<version>/SKILL.md` answers 404
  for one.
- Forks and merge requests are skills-only for now: `POST /api/fork` of a
  preset is `unsupported_kind` 400 (so no merge request can target one).
  `GET /api/skills/<name>` and its history work for presets too.

## Teams (`team.peckboard.com`)

A team is a set of PeckBoard servers. There are no accounts: a member is a
server, named by its install key (`public_key`, standard padded base64 —
the same key and text form as everywhere above). Same program and same
signed headers as the skills endpoints; `team.peckboard.com` is another
name for the same hub.

The hub is storage and a gatekeeper, not the authority. A team is its
**membership log**, and every member server replays and checks the whole
log itself (`peckboard-team-format` holds the format and the rules, shared
by both sides). The hub refuses a record that breaks the rules, but it has
no key a member would accept, so it cannot add a server to a team.

All team reads are signed and members-only. Signed `GET`s sign the empty
body. Ids in paths: a team id is 32 hex chars; invite and request ids are
`[A-Za-z0-9_-]`.

### Membership Log

A record: `{seq, prev, at, body, signer, signature}`.

- `body`: the change, as the exact JSON text that was signed. One of
  `{"type":"create","name","founder","label","salt"}`,
  `{"type":"add","key","role","label"}`, `{"type":"remove","key"}`,
  `{"type":"set_role","key","role"}`, `{"type":"rename","name"}`.
  `role` is `owner`, `admin` or `member`.
- `signature`: standard padded base64 Ed25519 signature by `signer` over
  `"peckboard-team-log-v1\n" + seq + "\n" + prev + "\n" + at + "\n" +
hex(sha256(body))`. Keys and signatures must be in exactly this text form.
- `prev`: `hex(sha256(message + "\n" + signer + "\n" + signature))` of the
  record before it (`message` = that record's signed text); empty for
  `seq` 0.
- The team id is the first 32 hex chars of
  `sha256("peckboard-team-id-v1\n" + body of record 0)`.

Rules: record 0 is `create`, signed by `founder`, who becomes an owner.
Owners may do everything. Admins may add and remove plain members. Any
member may remove itself. A team always keeps at least one owner. At most
200 members.

A member server remembers the newest `(length, head hash)` it has verified
and refuses a log that does not continue it, so hiding a removal by serving
older history is detected.

### Endpoints

- `POST /api/teams` (signed) `{record}` → 201 `{team_id, name}`. The record
  must be a valid record 0 signed by the caller. At most 20 teams per
  founding key.
- `GET /api/teams` (signed) → `{teams: [{team_id, name, role, members}]}`:
  the caller's teams.
- `GET /api/teams/<id>/log` (signed, member) → `{team_id, records}`.
- `POST /api/teams/<id>/log` (signed, member) `{record, request_id?}` →
  `{team_id, len, head}`. The record must be the next one and signed by the
  caller. With `request_id`, an `add` for that join request's key approves
  it and uses up its invite.
- `POST /api/teams/<id>/invites` (signed, owner/admin)
  `{invite_id, gate, expires_at}` → 201. At most 7 days ahead, 20 open
  invites per team. `GET` (signed, owner/admin) lists open invites;
  `DELETE /api/teams/<id>/invites/<invite_id>` withdraws one.
- `GET /api/teams/<id>/preview` with header `X-Peck-Invite:
<invite_id>.<gate>` (not signed) → `{team_id, name, members}`.
- `POST /api/teams/<id>/join` (signed by the joining server)
  `{invite_id, gate, proof, label}` → 201 `{request_id, team_id, name}`.
  One invite accepts up to 5 open requests.
- `GET /api/teams/<id>/requests` (signed, owner/admin) →
  `{requests: [{request_id, invite_id, key, label, proof, created_at,
invited_by}]}`.
- `GET /api/teams/<id>/requests/<request_id>` (signed by the server that
  filed it) → `{request_id, state}`, `state` = `pending`, `approved` or
  `rejected`. `DELETE` on the same path (same signer) takes the request
  back → 204.
- `POST /api/teams/<id>/requests/<request_id>/reject` (signed,
  owner/admin) → 204.

### Invites

The inviting server makes up `invite_id` and a random `secret` and builds
the link `<hub>/join#<team_id>.<invite_id>.<secret>`. The secret is never
sent to the hub:

- `gate = hex(sha256("peckboard-team-gate-v1\n" + secret))` is what the hub
  stores and what a joiner presents. It shows the joiner holds the link.
- `proof = hex(hmac_sha256(secret, "peckboard-team-join-v1\n" + team_id +
"\n" + joiner_key))` is opaque to the hub. The inviting server checks it:
  the request came from someone holding the link, for exactly this key.
- The verification code both people compare before approval is the first
  four bytes (big-endian) of `hmac_sha256(secret, "peckboard-team-verify-
v1\n" + team_id + "\n" + joiner_key)` mod 1,000,000, shown as `123 456`.
  It depends on the joining key, so someone else who got the link sees a
  different code.

Only the server that created an invite holds its secret, so only it can
check a request's proof and approve it.

### Errors

Additional codes: `not_member` 403 (also the answer for a team that does
not exist), `not_allowed` 403, `invite_invalid` 403, `already_member` 409,
`log_conflict` 409 (another change landed first: reload and retry),
`team_exists` 409, `invite_exists` 409, `bad_record` 422.

## Registration

`POST /api/register` (signed; body empty or `{}`, signed but not read) →
200 `{key_id, handle, registered_at, banned}`. Makes the calling server
known to the hub before it does anything else. Idempotent: it creates the
publisher row when missing and never changes an existing one, so calling it
again gives the same answer. A never-seen key pays the usual proof of work.
A banned key gets `banned` 403 like every signed route.

- `key_id`: the short public identifier the hub shows a person for a key —
  the first 16 hex digits of `sha256(public key bytes)`. Not a secret.
- `handle`: the current handle (`k-…` until the key picks one).
- `registered_at`: when the hub first saw the key (RFC 3339 UTC).

## Website Sign-In

People sign in to the hub's websites from their own PeckBoard. There are no
accounts: a browser session belongs to the install key that approved it.
The website can't reach a PeckBoard on a home network, so it works like a
TV device code:

1. The browser posts the form `POST /web/login` (no auth, Origin checked,
   see below). The hub creates a pending login — a code `XXXX-XXXX` (8
   characters from `ABCDEFGHJKMNPQRSTUVWXYZ23456789`: no 0/O, 1/I/L), the
   site it started on (the request's `Host`), a browser label from the
   User-Agent (`Firefox on Linux`, unknown → `a browser`), valid for 10
   minutes — sets the login cookie (a random secret; only its SHA-256 is
   stored) and redirects (303) to `GET /web/login`.
2. `GET /web/login` shows the code and tells the user to open their
   PeckBoard → Settings → Websites, type it and press Approve. It reloads
   itself every 3 seconds (`<meta http-equiv="refresh">`, no JavaScript).
   Once the login is approved, that load creates the session, sets the
   session cookie, clears the login cookie and redirects (303) to `/`. An
   expired login says so, with a "Start again" button.
3. The user's PeckBoard approves with signed requests (the signed headers
   above; signed `GET`s and `DELETE`s sign the empty body).

The session is only ever issued to the browser holding the login's secret:
an approved code can't be claimed from another browser, and starting a
login can't plant a session in someone else's browser.

### Routes (Signed)

- `GET /api/web/login/<code>` → `{code, site, browser, started_at,
expires_at}` (`code` as `XXXX-XXXX`, times RFC 3339 UTC). Code matching
  ignores case and dashes. 404 `not_found` for an unknown, expired, already
  approved or already used code.
- `POST /api/web/login/<code>/approve` (body empty, or anything — it is
  signed but not read) → `{expires_at, key_id, handle}`: when the session
  will end (30 days from the approval) and who it signs in as. 404
  `not_found` for an unknown, expired or already used (claimed) code; 409
  `already_used` when it is already approved and waiting for the browser.
  A banned key is refused (`banned` 403) as everywhere.
- `GET /api/web/sessions` → `{sessions: [{id, site, browser, created_at,
last_seen_at, expires_at}]}`: the signing key's live sessions, newest
  first, one per site the user signed in on or carried the sign-in to
  (`site` tells them apart). `id` is a public id, never the cookie.
  `last_seen_at` is updated at most once a minute.
- `DELETE /api/web/sessions/<id>` → 204: ends that one session (one site);
  404 `not_found` when it is not one of this key's sessions.
- `DELETE /api/web/sessions` → 204: ends every website session of this
  install, on every site.

### Cookies

Every cookie is host-only (never a `Domain` attribute: other things live
under peckboard.com that the hub does not run), `Path=/`, HttpOnly,
SameSite=Lax and Secure, with the `__Host-` prefix so a sibling subdomain
can neither plant nor shadow it:

| Cookie              | Holds                                                | Lifetime   |
| ------------------- | ---------------------------------------------------- | ---------- |
| `__Host-pb_login`   | the pending login's secret                           | 10 minutes |
| `__Host-pb_session` | 32 random bytes, base64url (only the SHA-256 stored) | 30 days    |
| `__Host-pb_handoff` | the handoff state (see below)                        | 2 minutes  |

With `PECKBOARD_HUB_INSECURE_COOKIES` (an explicit opt-in for local
plain-HTTP runs and tests, off by default, never inferred from a request)
the prefix can't be used: the names are `pb_login`, `pb_session` and
`pb_handoff`, without Secure. The hub never reads `X-Forwarded-Proto` or
`X-Forwarded-For`.

### Origin Checks

SameSite keeps other sites out, but not sibling subdomains of
peckboard.com, so every state-changing browser request checks the `Origin`
header. It must be `https://<a host in PECKBOARD_HUB_HOSTS>`; a missing or
`null` Origin is refused (400, a plain page):

- `POST /web/login`: any hub host.
- `POST /web/logout`: this host only, plus the form's `csrf` token (403
  when it is wrong).
- `POST /web/handoff`: another hub host, never this one.

With `PECKBOARD_HUB_HOSTS` unset (tests, local runs) the Origin's host must
be the request's own host, over http or https.

### Handoff Between Sites

Each site has its own session, so signing in on one carries over to
another without a second code. A is the site the user is signed in on, B
the one they go to; both in `PECKBOARD_HUB_HOSTS`. The token never appears
in a URL (the proxy logs query strings), and it is bound to the browser
that asked and to B, so nobody can sign a visitor in as someone else.

1. Signed in on A, the header's link to B is
   `https://B/web/handoff/start?from=A` (signed out: `https://B/`).
2. `GET B/web/handoff/start?from=A`: already signed in on B → 303 `/`.
   `from` not another listed host → 400. Otherwise B sets
   `__Host-pb_handoff` to a random state and answers 303
   `https://A/web/handoff/authorize?to=B&state=<hex sha256 of the state>`
   (only the hash travels; it is not a secret).
3. `GET A/web/handoff/authorize?to=B&state=…`: `to` not another listed
   host, or `state` not 64 hex digits → 400. Not signed in on A → 303
   `https://B/`, nothing created. Signed in → A stores a one-time token (32
   random bytes, only the hash stored, 60 seconds) bound to the key, to B
   and to the state hash, and shows "Continue to B as <handle>": one button,
   a form `method=post action="https://B/web/handoff"` with the token in a
   hidden field `token`. No auto-submit. This page's CSP widens
   `form-action` to `'self'` plus `https://<host>` for every listed host
   (`frame-ancestors 'none'` stays), and it is sent with
   `Referrer-Policy: strict-origin`, so the cross-origin POST carries the
   real `Origin: https://A` (with `no-referrer` or `same-origin` it would
   be `null`) and nothing but the origin as Referer.
4. `POST B/web/handoff`: the token is burned first, whatever happens next.
   B then checks the Origin (another hub host), that the token existed, has
   not expired and names B, and that SHA-256 of the state cookie equals the
   token's state hash. All good → B creates its own session (own row, same
   key, `site` = B, ending when A's does), sets its session cookie, clears
   the state cookie and redirects (303) to `/`. Anything else → 400 "That
   link has expired. Sign in again." The state cookie is SameSite=Lax: the
   hub hostnames share peckboard.com, so this POST is same-site and the
   cookie is sent.
5. Every `/web/handoff*` response carries `Referrer-Policy: no-referrer`,
   except the Continue page (`strict-origin`, above).

With `PECKBOARD_HUB_HOSTS` unset the same flow runs on one host: `from` and
`to` must be the request's own host, and the URLs are relative.

### Limits

At most 10,000 pending logins (the oldest go first) and 20 sessions per key
(the oldest go first); expired logins, sessions and handoff tokens are
purged as new ones are made. The signed routes share the nonce and
proof-of-work path of every signed request, which limits code guessing.

## Web Pages

Server-rendered, read-only, no JavaScript. `/` depends on the host's first
label: `skills.` → the skills catalog (search with `?q=`), `assistant.` →
the assistant presets, `team.` → a short teams page; any other host shows
the skills catalog, and `?site=skills|assistant|team` overrides the host.
`/s/<name>` shows a skill (description, versions, the `SKILL.md` body),
`/a/<name>` a preset (its job). The header shows "Sign in with your
PeckBoard" or "Signed in as <handle>" with the `key_id` in small text.

When `PECKBOARD_HUB_HOSTS` is set, the pages and every `/web/*` route answer
only on those hosts; any other `Host` gets 421 (Misdirected Request) with a
one-line text body. The machine routes (`/index.json`, `/skills/…`,
`/assistants/…`, `/groups/…`, `/api/…`) answer the same on every host.

Every page is sent with a strict `Content-Security-Policy` (`default-src
'none'`, stylesheet `/web/site.css` only, `form-action 'self'`,
`frame-ancestors 'none'`), `X-Content-Type-Options: nosniff`,
`Referrer-Policy: same-origin` (stricter on the handoff routes) and
`Cache-Control: no-store`. The hub never sends `Strict-Transport-Security`:
the load balancer does.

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

## Public Listing

Every team is private unless one of its **owners** lists it. Listing makes
only this public: the team id, a name and a one-line description written for
the purpose, and the number of members (counted by the hub from the log).
The member list, labels, keys, the team's own name and everything the team
shares stay members-only.

### Listing Document

A listing is its own signed document, **not a log record**: servers that
predate a record kind refuse a log that holds it, so a new kind would break
the team for them. Existing records are judged exactly as before, and a
server or team that never uses listings sees no difference.

```json
{
  "team_id": "<32 hex>",
  "seq": 0,
  "prev": "",
  "log_len": 3,
  "log_head": "<hash of record log_len - 1>",
  "listed": true,
  "name": "Anvil Makers",
  "description": "We make anvils.",
  "at": "2026-12-01T10:00:00Z",
  "signer": "<owner key>",
  "signature": "<base64 Ed25519>"
}
```

- All fields are required; unknown fields are refused.
- `seq` / `prev`: listings of one team form a chain. The first has `seq` 0
  and an empty `prev`; each next one has the stored `seq` + 1 and `prev` =
  `hex(sha256(message + "\n" + signer + "\n" + signature))` of the stored
  one. So an older listing cannot be sent again, and in particular cannot
  undo an unlisting.
- `log_len` / `log_head`: the end of the membership log when it was signed.
- `listed: false` takes the team off the list; `name` and `description` are
  then empty strings.
- `name`: 1 to 60 characters. `description`: 0 to 200 characters. Both one
  line of plain text (no control characters, line or paragraph separators or
  bidirectional overrides), no leading or trailing spaces.
- `at`: RFC 3339, at most 40 characters. Signed, not checked.
- `signature`, by `signer`, over these lines joined with `\n`:
  `peckboard-team-listing-v1`, `team_id`, `seq`, `prev`, `log_len`,
  `log_head`, `listed` (`true` / `false`), `at`, `hex(sha256(name))`,
  `hex(sha256(description))`.

A listing may be **stored** only if it follows the stored one, names the
log's current end, is signed by a current owner and has valid text. A stored
listing **counts** only while `listed` is true and its signer has been an
owner at `log_len` and ever since; demoting or removing the signer takes the
team off the list, and making them an owner again does not bring it back
(another listing does). The hub also hides a listing whose signer is banned,
and screens `name` and `description` with the content guard used for
published text. The rules are `Listing::check_new` and `Listing::in_effect`
in `peckboard-team-format`; a member server uses the same ones.

### Routes

- `GET /api/teams/<id>/listing` (signed, member) → `{listing, public}`:
  the stored listing or `null` (what the next one must follow), and whether
  the team is listed right now.
- `PUT /api/teams/<id>/listing` (signed, owner) `{listing}` →
  `{team_id, listed, seq}`. `listing.signer` must be the caller. Lists,
  changes the text, or unlists; takes effect at once.
- `GET /api/teams/public?q=` (no signature) →
  `{teams: [{team_id, slug, name, description, members, listed_at}]}`,
  sorted by name. `q` matches name or description, ignoring case.
- `GET /api/teams/public/<id or slug>` (no signature) → one such object,
  or `not_found` 404. The slug is made from the name plus the first 8 chars
  of the id, so it changes when the name does.
- `GET /api/teams/my-requests` (signed) →
  `{requests: [{request_id, team_id, team_name, label, state,
created_at}]}`: the caller's own join requests **from the public page**,
  newest first (at most 100). `team_name` is the public name at the time of
  asking.
- `GET /api/teams/<id>/requests?include=public` (signed, owner/admin): the
  usual list plus the public-page requests. Every entry then has `source`:
  `invite` or `public`. A public one is
  `{request_id, invite_id: null, key, label, proof: null, created_at,
invited_by: null, source: "public"}`. Without `include=public` they are
  not listed, so a server that predates them never sees a request it cannot
  explain. (The query string is not part of the signed message.)

### Request to Join

`POST /web/teams/<team id>/join` (form `csrf`, `label`; a signed-in web
session on this host; `Origin` of this host) files a join request for the
session's install key. `label` (1 to 64 characters) is the name that server
would have in the team. Success is a 303 to `/t/<slug>?r=sent`, `already`
or `member`.

There is no invite, so there is no `proof`, and the hub's word is all that
says who the key belongs to. What keeps the owner in control:

- the request is marked `source: "public"`, and a client must show it as
  coming from the public page, from someone who was **not** invited;
- nothing is shared until an owner or admin signs the `add` record, with
  `request_id`, exactly as for an invited server (only the requesting key can
  be added; the hub does not fix the role, so a client should offer `member`);
- both people can compare a code, computed on each side and never taken from
  the hub: the first 16 hex chars of
  `sha256("peckboard-team-public-request-v1\n" + team_id + "\n" + key)`
  shown as `abcd ef01 2345 6789` (`public_request_code`). Anyone can
  compute it for any key; it is long enough that nobody can make up a key
  with another key's code. Unlike an invite's code it does not show that the
  person was sent anything.

The requester follows the request with `my-requests`, or
`GET` / `DELETE /api/teams/<id>/requests/<request_id>` as for an invited
request. `reject` works the same way. Approving one leaves invites and other
requests alone. Unlisting stops new requests; open ones stay for the owners
to answer.

Limits: one open public request per team and key, 5 open per key across
teams, 50 open per team. One nobody answers is `rejected` after 30 days. A
banned key has no web session and no signed access, and its requests are not
listed.

### Listing Errors

`not_member` 403, `not_allowed` 403 (not an owner), `bad_request` 400 (the
signer is not the caller, or the body is not `{listing}`), `log_conflict`
409 (the log or the stored listing moved on: reload, sign again),
`bad_record` 422 (another team's listing, bad text or signature), and the
content guard's findings, as for publishing. In the browser: a page with 400
(`Origin`, name), 403 (signed out, stale form), 404 (not listed) or 409 (too
many requests waiting).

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
- `POST /web/install` and `POST /web/requests/<id>/cancel`: this host
  only, plus the `csrf` token (see "Install Requests").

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
the assistant presets, `team.` → the publicly listed teams (search with
`?q=`); any other host shows the skills catalog, and
`?site=skills|assistant|team` overrides the host. `/s/<name>` shows a skill
(description, versions, the `SKILL.md` body), `/a/<name>` a preset (its
job), `/t/<team id or slug>` a listed team (see [Public
Listing](#public-listing)). The header shows "Sign in with your PeckBoard"
or "Signed in as <handle>" with the `key_id` in small text.
PeckBoard" or "Signed in as <handle>" with the `key_id` in small text.

When `PECKBOARD_HUB_HOSTS` is set, the pages and every `/web/*` route answer
only on those hosts; any other `Host` gets 421 (Misdirected Request) with a
one-line text body. A listed host whose first label is not `skills`,
`assistant` or `team` (e.g. `memory.`) has no pages: every page and `/web/*`
route there (except `/web/site.css`) answers a neutral "Nothing to see here"
page linking the three sites, 200 on `/` and 404 elsewhere, with no sign-in.
The machine routes (`/index.json`, `/skills/…`, `/assistants/…`,
`/groups/…`, `/api/…`) answer the same on every host.

Every page is sent with a strict `Content-Security-Policy` (`default-src
'none'`, stylesheet `/web/site.css` only, `form-action 'self'`,
`frame-ancestors 'none'`), `X-Content-Type-Options: nosniff`,
`Referrer-Policy: same-origin` (stricter on the handoff routes) and
`Cache-Control: no-store`. The hub never sends `Strict-Transport-Security`:
the load balancer does.

## Install Requests

A visitor signed in on a hub site can ask their own PeckBoard to install a
skill or an assistant preset. The site cannot reach that PeckBoard, so the
hub only **queues a request** for the install key of the web session. The
PeckBoard fetches its pending requests with signed calls, its admin
confirms or declines each one **inside PeckBoard**, and the PeckBoard
reports the outcome back. The hub never installs anything and never treats
a request as approved: only the key's own signed report changes a request
to `installed` or `declined`.

A request is created only by a live web session (never by a signed call)
and resolved only by the key it belongs to. A banned key has no web
session and is refused by every signed route, so it can neither ask nor
read.

### Request States

| State       | Meaning                                                          |
| ----------- | ---------------------------------------------------------------- |
| `pending`   | waiting for the user to confirm in their PeckBoard               |
| `installed` | the PeckBoard reported it installed                              |
| `declined`  | the PeckBoard reported the user declined it                      |
| `cancelled` | the visitor cancelled it on the website                          |
| `expired`   | it stayed `pending` for 7 days (it expired at creation + 7 days) |

Limits: at most 50 `pending` requests per key (more are refused with a
plain page, 409); at most one `pending` request per key and item (asking
again returns the existing one). Rows that ended more than 30 days ago are
purged as new requests are made.

### Browser Routes

All server-rendered, no JavaScript, the same layout and headers as the
other pages. State-changing forms check `Origin` (this host only) and the
form's `csrf` token (the same token as the sign-out form).

- On `/s/<name>`, `/a/<name>` and each catalog row, for a listed item only
  and only of the kind that page is about: signed in → an **Install to my
  PeckBoard** button, a form `POST /web/install` with hidden fields `csrf`,
  `kind` (`skill` | `assistant`) and `name`; when a request for that item
  is already pending, "Waiting for you to confirm in your PeckBoard"
  instead. Signed out → "Sign in with your PeckBoard to install this." with
  the sign-in button (once above a catalog list, not on every row).
- `POST /web/install`: wrong or missing Origin → 400; not signed in → 403
  "Sign in first"; wrong or missing `csrf` → 403; unknown `kind` → 400; an
  item that is not listed as that kind (unknown, yanked, removed, or the
  other kind) → 404 "This cannot be installed"; 50 pending → 409. The
  version asked for is the newest listed version at that moment.
  Otherwise 303 to `/web/requests/<id>?r=…`:
  - `r=sent`: a new request.
  - `r=already`: a request for that item was already pending (the same id).
  - `r=installed`: that version was already installed through a request;
    no new request is made. A newer listed version, or an item whose last
    request was declined, cancelled or expired, gets a new request.
- `GET /web/requests/<id>`: one of the signed-in key's requests, with the
  next step in plain words ("Open your PeckBoard → Settings → Websites. It
  will ask you to confirm before anything is installed.") and Cancel while
  pending. Another key's or an unknown id → 404.
- `GET /web/requests` ("Your requests", linked from the header when signed
  in): the key's requests on every site, newest first (at most 100), with
  the state in words and a Cancel button on pending ones. Signed out: a
  sentence and the sign-in button.
- `POST /web/requests/<id>/cancel` (form `csrf`): wrong Origin → 400; wrong
  token → 403; otherwise the request is cancelled if it is this key's and
  pending, and the answer is 303 `/web/requests` either way.

### Routes (Signed)

The signed headers above; the `GET` signs the empty body.

- `GET /api/web/install-requests` → 200
  `{requests: [{id, kind, name, version, site, browser, created_at}]}`:
  this key's `pending` requests, oldest first. `id` is 24 hex digits;
  `kind` is `skill` or `assistant`; `version` is the version that was
  listed when the visitor pressed Install; `site` is the hub host it was
  pressed on (e.g. `skills.peckboard.com`); `browser` a label like
  `Firefox on Linux`; `created_at` RFC 3339 UTC. Cheap enough to poll.
- `POST /api/web/install-requests/<id>/result` with the JSON body
  `{"result": "installed" | "declined"}` → 204. 400 `bad_request` for any
  other body or value; 404 `not_found` when the id is not this key's or the
  request is no longer `pending` (already reported, cancelled on the
  website, or expired).

Errors use the usual `{error, code}` body; a banned key gets `banned` 403.

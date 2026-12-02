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
  `assistant_name`, `color` as `#rrggbb`, optional `requires`, see
  Dependencies below) followed by the job text. The hub runs
  `validate_preset` from `peckboard-skill-format` on it (`invalid_preset`
  400 with the reason). A preset can't have a fork name (`name@handle`) or
  `groups` (`bad_request` 400). The content guard runs over the whole
  document, the title and job included. The response `url` is the
  `ASSISTANT.md` route below.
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

### Dependencies (Per-Part Scope)

A preset may bring skills and memory along. Each part names its own
source, which is also its scope; the preset's scope does not carry over to
its parts. Rules and types: `peckboard-skill-format` (`PresetDependency`,
`DepSource`, `check_part_scopes`, `PresetBody::hub_dependencies`,
`PresetDependency::availability`, `members_only_label`).

```yaml
requires: # in the preset body's frontmatter; written only when non-empty
  - skill home-scenes 1.0.2 hub
  - memory home-notes 1.1.0 team:0123456789abcdef0123456789abcdef
```

- One line per part: `<skill|memory> <name> <version> <source>`. The version
  is exact semver (no ranges). `source` is `hub`, `team:<team_id>` or
  `local`. At most 16 parts; the same kind + name only once. A malformed
  line refuses the preset (`validate_preset` → `invalid_preset` 400).
- **Never wider than the preset** (`check_part_scopes`, run with the scope
  of where the preset is going):

  | Preset scope  | Parts it may have                      |
  | ------------- | -------------------------------------- |
  | public (hub)  | `hub`, `team:<any team>`               |
  | team `<id>`   | `hub`, `team:<id>` (its own team only) |
  | private/local | any, `local` included                  |

  A `hub` part is a link to something already public, so it widens nothing.
  `local` never leaves the server: the hub refuses a published preset with
  one (`invalid_preset` 400), and a server checks the same before pushing to
  a team source.

- **A team part stays in that team's source.** It is never uploaded to the
  hub, whatever the preset's scope. Publishing order: parts to their own
  sources first, then the preset.
- **What the hub resolves**: only `hub` parts. On publish each must name a
  listed (not yanked or taken down) version of that kind (a skill or a
  memory item), else `unresolved_dependency` 400 with the line. A `local`
  part is `invalid_preset`. A `team:` part is never resolved, fetched or
  stored by the hub, and never makes it refuse a public preset.
- **Changelog**: any published document may carry the optional frontmatter
  list `changes:` (`format::changelog`: at most 12 lines of 1–200
  characters, no control characters, else `bad_request`). It is screened
  like the body, shown on the versions page, and not part of `SkillDoc`.
- **Versions page** (`/assistants/<name>/versions`): listed versions, newest
  first (at most 30), each with its `changes` plus what the document shows
  changed from the version before (parts added, dropped, moved; new job
  text). The owner has an Unpublish button per version (`unpublish` with
  `version`).
- **Unpublishing a version** (the website's `unpublish` action with
  `version`; on the hub a yank) hides it from the indexes, the versions
  page, new installs and new presets' hub parts. A server that pinned it can
  still fetch `ASSISTANT.md` / `SKILL.md` / `MEMORY.md` for that version.
  Publishing a new version is the ordinary publish with a higher version.
- **Listing**: `/assistants/index.json` entries gain `requires` (always an
  array, `[]` when none) and the preset page lists every part, each as
  `{kind, name, version, source}`. The document says them, so a part's name
  and version are public; the publish UI must say so. A team part is shown
  with `members_only_label`: "`<team name>` members only", using the team's
  public listing name (`Listing`) if it has one, else "Team members only".
  Its content is never shown; the hub doesn't have it.
- **Install depends on who installs.** The server resolves each part itself,
  never through the hub: `hub` parts from the hub, `team:` parts from its
  own source for that team. `availability` asks the server's own verified
  team list (never the hub). A server outside the team installs the preset
  without that part and the confirm screen says "not included (team members
  only)" (`NOT_INCLUDED_TEAM_ONLY`). A pinned version that is gone (yanked,
  taken down) is likewise left out and named.
- Old presets have no `requires:` line and render byte-identically.

### Memory Items (`kind: memory`)

A memory item is notes an assistant starts with: a third kind of the same
document (`Kind::Memory` in `peckboard-skill-format`), with the same
storage, versions, sources and content guard as a skill.

- **Filed** at `memory/<name>/<version>/MEMORY.md` (a directory per item, so
  it never collides with a team-memory note, `memory/<slug>.md`). Name rules
  as a preset: `valid_name`, no fork names, no `groups`.
- **Body**: one note per line, `- <category>: <text>`; blank lines are
  skipped. `category` is one of `fact`, `preference`, `convention`,
  `decision`, `pending` (`MEMORY_NOTE_CATEGORIES`). At least one note, at
  most 200, each one line of at most 2000 characters
  (`parse_memory_notes` / `validate_memory_notes`).

  ```text
  ---
  name: home-notes
  description: How the house is set up
  version: 1.0.0
  tags: []
  groups: []
  kind: memory
  ---
  - fact: Living room lights are three Hue bulbs called sofa, window, shelf.
  - convention: Ask before turning anything off in the kids' rooms after 19:00.
  ```

- **Personal details**: besides the content guard, notes are screened with
  `guard::scan_note` (= `scan` + `scan_personal`: phone numbers, a password
  or PIN written in words, street addresses). A server exporting an
  assistant's memory unticks every flagged note; the user may tick it back
- **Hub** (stores them since this section): `POST /api/publish` of a
  `kind: memory` document needs a `valid_name`, no fork name, no `groups`,
  and notes that pass `parse_memory_notes` (`invalid_memory` 400). The
  content check is `guard::check_memory_item` (the skill check plus
  `scan_personal` over the notes), so a phone number, password or street
  address refuses the item (`content_findings`).
  - `GET /memory/index.json`: the `/index.json` shape (`groups` always
    `[]`); each entry adds `notes` (count in the newest listed version) and
    `author`.
  - `GET /memory/<name>/<version>/MEMORY.md`: the stored document, cached
    like `SKILL.md`; 404 for another kind's name. Memory items are never in
    `/index.json` or `/assistants/index.json`.
  - Yank, takedown and ban work as for a skill. `POST /api/fork` is
    `unsupported_kind`.
    sources carry memory items today.
- **Installing** a memory item into an assistant (PeckBoard, not the hub)
  adds each note to that assistant's own notes, never expiring, marked with
  where it came from (`memory:<name>@<version>`) and keeping its category, so
  exporting that assistant's memory again keeps it. A note it already has is
  not added twice.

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
   PeckBoard → Settings → Marketplace → Website account, type it and press
   Approve. It reloads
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

At most 10,000 pending logins and 20 sessions per key (the oldest go first).
When the 10,000 are full a new sign-in is refused with 429 `rate_limited`
(other people's pending codes are never evicted), and one client address
may start at most 20 sign-ins per 10 minutes (429, counted in memory);
expired logins, sessions and handoff tokens are
purged as new ones are made. The signed routes share the nonce and
proof-of-work path of every signed request, which limits code guessing.

## Web Pages

Server-rendered; every page is complete and usable without JavaScript
(the live script only updates elements marked `data-live-*`, see Page
Security and Live Updates). The look is the A1 theme in
`src/web/site.css`; no inline styles.

**Shell.** Every page on the `skills.`, `assistant.` and `team.` hosts has
the logo, the sections **Marketplace** (this host's `/` on `skills.` and
`assistant.`, else the skills site), **Teams** (the team site) and, when
signed in, **My PeckBoard** (`/web/me`), then either "Sign in with your
PeckBoard" or the signed-in server pill (`Signed in as <handle>` with the
`key_id` in small text, linking to `/web/me`), "Your requests" and Sign
out. The footer links the three sites by host name. Cross-site links go
through the handoff when signed in.

**Marketplace** (`/` on `skills.` and `assistant.`; any other site host
without `?site=` shows it too): skills and assistant presets in one
catalog. Filters are query parameters, applied on the server (so a
filtered view is a link), all optional and repeatable where noted:

| Parameter | Values                                                                                   |
| --------- | ---------------------------------------------------------------------------------------- |
| `q`       | search text (name, title, description, tags, publisher)                                  |
| `type`    | `all`, `skill`, `assistant`, `memory` (default: `assistant` on `assistant.`, else `all`) |
| `cat`     | a `format::Category` id; repeatable (any of them)                                        |
| `works`   | a `works_with` id; repeatable (any of them)                                              |
| `missing` | `1`: "Not on my PeckBoard" (signed in only)                                              |
| `recent`  | `1`: newest listed version at most 30 days old                                           |
| `by`      | a publisher handle                                                                       |
| `sort`    | `installs` (default), `newest`, `name`                                                   |
| `page`    | 1-based; 24 items a page                                                                 |

Malformed values are dropped (never echoed into a link). The filter rail's
options are links that toggle one parameter, with counts that leave that
facet out; the publisher is a GET form. Active filters show as chips whose
× removes one, plus Clear all, the result count, sort links, an empty
state and paging.

**Item pages**: `/s/<name>` (skill: description, works with, tags, the
`SKILL.md` body), `/a/<name>` (preset: "Comes with" list of its parts,
suggested name, its job; the panel counts what an install brings; team
parts show name and "<team> members only" and nothing else) and
`/m/<name>` (memory item: every note with its category), with
the publisher, newest version, install count, last update, a version list
with dates and the install panel (Install Requests). Its status line is
`<div class="st" role="status" data-live-topic="install_request"
data-live-kind="skill|assistant|memory" data-live-name="<name>"
data-live-request="<pending id or empty>">` with a `<span data-live-text>`.

**Teams**: `/` on `team.` lists the publicly listed teams (search with
`?q=`), each card opening `/t/<team id or slug>` (see [Public
Listing](#public-listing)), where Request to join is. A pending request's
state line carries `data-live-topic="join_request"`, `data-live-team="<team id>"`
and `data-live-request="<request id>"`.

**My PeckBoard** (signed in; a sign-in prompt otherwise): `/web/me`
(overview: status, counts, recent activity) and `/web/me/skills`,
`/assistants`, `/memory`, `/teams` (with join requests), `/published`,
`/activity`. **Assistants** shows where each came from, its installed
version, an update pill, Update / Rename / Versions / Edit job / Delete
(all but Rename confirmed in PeckBoard) and the assistants this server
published. **Memory** lists installed memory items (Update, Remove).
**Published** lists versions and installs, links the versions page, says a
new version is finished in PeckBoard, and Unpublish.
**Activity** merges, by time, the key's install requests with the website
actions the hub relayed to its server (sent, waiting for confirmation, done,
declined, refused, failed; the server's one-line message, escaped). The
actions are kept in memory only: the newest 50 per server for 7 days, gone
when the hub restarts.
They show the key's own server only: from its newest dashboard snapshot
(Server Live Channel) when there is one, else from what the hub knows
(its teams in the hub's log copy, its published items, its install
requests). The pane is `<section data-live-topic="dashboard"
data-live-part="<part>">`; the server card carries `data-live-server` and
`data-live-online`.

**Action forms.** Every change offered on My PeckBoard is a form
`POST /web/me/act` with `data-live-action="<kind>"` (a Website Actions
kind), `data-live-class="direct|confirm"` (display only, from
`actions::CLASSIFICATION`), a hidden `csrf`, and the action's `params` as
fields named exactly as in the Kinds table (booleans `true`/`false`,
numbers in decimal), plus a `<span data-live-action-status>`. The live
script reads those fields, builds and signs the `ActionPayload` and sends
it to `POST /web/actions`; a form posted without script gets 501 "Not
available yet" (no browser key, nothing is sent).

When `PECKBOARD_HUB_HOSTS` is set, the pages and every `/web/*` route answer
only on those hosts; any other `Host` gets 421 (Misdirected Request) with a
one-line text body. A listed host whose first label is not `skills`,
`assistant` or `team` (e.g. `memory.`) has no pages: every page and `/web/*`
route there (except `/web/site.css`) answers a neutral "Nothing to see here"
page linking the three sites, 200 on `/` and 404 elsewhere, with no sign-in.
The machine routes (`/index.json`, `/skills/…`, `/assistants/…`,
`/groups/…`, `/api/…`) answer the same on every host.

Every page is sent with a strict `Content-Security-Policy` (see Page
Security), `X-Content-Type-Options: nosniff`, `Referrer-Policy:
same-origin` (stricter on the handoff routes) and `Cache-Control:
no-store`. The hub never sends `Strict-Transport-Security`: the load
balancer does.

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

- On `/s/<name>`, `/a/<name>` and `/m/<name>`, for a listed item only and
  only of the kind that page is about: signed in → a **Send to <server>**
  button, a form `POST /web/install` with hidden fields `csrf`, `kind`
  (`skill` | `assistant` | `memory`) and `name`; when a request for that item is already
  pending, "Waiting for you to confirm in your PeckBoard" instead; when the
  server already has it, "On <server>". Signed out → "Sign in with your
  PeckBoard to install this." with the sign-in button. Marketplace cards
  link to these pages and carry no form.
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
  next step in plain words ("Open your PeckBoard → Settings → Marketplace →
  Requests. It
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
  `kind` is `skill`, `assistant` or `memory`; `version` is the version that was
  listed when the visitor pressed Install; `site` is the hub host it was
  pressed on (e.g. `skills.peckboard.com`); `browser` a label like
  `Firefox on Linux`; `created_at` RFC 3339 UTC. Cheap enough to poll.
- `POST /api/web/install-requests/<id>/result` with the JSON body
  `{"result": "installed" | "declined"}` → 204. 400 `bad_request` for any
  other body or value; 404 `not_found` when the id is not this key's or the
  request is no longer `pending` (already reported, cancelled on the
  website, or expired).

Errors use the usual `{error, code}` body; a banned key gets `banned` 403.

## Item Metadata

Two optional frontmatter keys on a `SKILL.md` / `ASSISTANT.md`, for the
marketplace filters. The rules live in `peckboard-skill-format`
(`format::Category`, `format::normalize_works_with`, checked by
`parse_skill`), so the hub (on publish) and PeckBoard (on read) judge a
document the same way.

```yaml
category: devops # one value
works_with: [claude, codex] # inline or block list
```

- `category`: one of `coding`, `design`, `devops`, `writing`, `research`,
  `home`, `other`. A fixed list: a new value is a change to the format crate,
  deployed to the hub before any core release uses it. Missing → `other`.
  Unknown, or a list → the document is refused (`bad_request` 400 on
  publish).
- `works_with`: provider ids — `any`, or the provider prefix of a model id
  (`claude`, `codex`, `grok`, `cursor`, `kimi`, `ollama`, …). Each
  `[a-z][a-z0-9-]{0,23}`; at most 8; duplicates dropped; `any` only alone.
  Missing or empty → `[any]`. A well-formed id the build has no label for
  (`format::KNOWN_WORKS_WITH`) is accepted and shown as the id, so an older
  install never refuses a document naming a newer provider.
- Old documents stay valid and unchanged: `serialize_skill` writes the two
  keys only when they differ from the defaults, so a document without them
  renders byte-identically (the publish signature covers its SHA-256).
- Index entries (`/index.json`, `/assistants/index.json`) and
  `GET /api/skills/<name>` gain `category` and `works_with` from the newest
  listed version (always present, defaults filled in). Index entries also
  gain `published_at` (RFC 3339 UTC): when that newest listed version was
  published ("Updated this month" and "Newest" on the marketplace).

### Install Counter

The marketplace shows how many PeckBoards installed an item. A row
`(name, install key)` is added (once; `item_installs`) when that key itself
reports the item installed: `POST /api/web/install-requests/<id>/result`
with `installed`, or (live layer) an `install` / `update` action whose
result is `done` (`Store::record_install`). Nothing a browser or the hub
says on its own counts. The same rows are what "Not on my PeckBoard"
leaves out until the server's dashboard snapshot (which lists everything
installed) is there.

## Page Security (Pages With Script)

Pages stay server-rendered and work without JavaScript. Pages that use live
updates or website actions load one first-party script; with it, every page
response carries:

```
Content-Security-Policy: default-src 'none';
  script-src https://<this host>/static/live.<hash>.js;
  style-src 'self';
  img-src 'self' data:;
  connect-src 'self' wss://<this host>;
  form-action 'self' <handoff targets>;
  base-uri 'none';
  object-src 'none';
  frame-ancestors 'none';
  require-trusted-types-for 'script';
  trusted-types 'none'
```

- The script is one static file at a content-hashed path
  (`/static/live.<hash>.js`, `<hash>` from its SHA-256), loaded with
  `<script src=… integrity="sha256-…">`. `script-src` names exactly that
  URL (not `'self'`), so no other file on the host can run as script. A
  URL source, not a `'sha256-…'` source: hash sources for external scripts
  are not honoured by every browser (WebKit). No inline script, no `eval`,
  no `'unsafe-*'`.
- `form-action` lists `'self'` plus the `https://<host>/web/handoff`
  targets on the other hosts in `PECKBOARD_HUB_HOSTS` (Handoff Between
  Sites), nothing else; the handoff pages keep their own stricter rules.
- Trusted Types with no policy (`trusted-types 'none'`): the script never
  turns a string into HTML. It changes text (`textContent`), attributes and
  classes of elements the server rendered, or navigates. Every value shown
  from a frame is text.
- `connect-src` names `wss://<host>` explicitly (older WebKit does not treat
  `'self'` as covering WebSockets).
- **Every response that carries user-supplied text** (pages, JSON, plain
  text, errors, frames' HTTP fallbacks) has `X-Content-Type-Options:
nosniff` and a non-script `Content-Type` (`text/html; charset=utf-8`,
  `application/json`, `text/plain; charset=utf-8`), so none of it can be
  loaded as a script. Only the hashed script file is `text/javascript`.

## Live Updates (Browser)

`GET /web/live` upgrades to a WebSocket that **only pushes** state changes
from the hub to a page. The page sends nothing: any data frame from it
closes the socket (4400). Every action stays on an Origin-checked `POST`.
Frame types: `live::HubToBrowser`, `live::BrowserEvent` in
`peckboard-skill-format`.

### Auth

- `Origin` must be this host (`https://<host in PECKBOARD_HUB_HOSTS>`, or
  the request's own host when unset); otherwise 403 before the upgrade.
- Authorised by cookies only. **No token, code or id in the URL or query
  string** (`/web/live`, nothing after it).
- A web session (`__Host-pb_session`) gets events about its own key's
  things. A socket holding only a login cookie (`__Host-pb_login`) gets the
  `login` event of that login and nothing else. Neither cookie → 403.
- When the session ends (sign out, `DELETE /api/web/sessions…`, expiry)
  the hub closes its sockets with 4401.

### What It Pushes

No subscriptions: right after `hello` the hub sends the current state of
everything the socket gets, then each change.

```json
{"type": "hello", "server_time": 1700000000, "ping_secs": 25, "signed_in": true}
{"type": "event", "event": {"topic": "login", "state": "pending|approved|expired"}}
{"type": "event", "event": {"topic": "install_request", "id": "…", "state": "pending|installed|declined|cancelled|expired"}}
{"type": "event", "event": {"topic": "join_request", "team_id": "…", "request_id": "…", "state": "pending|approved|rejected"}}
{"type": "event", "event": {"topic": "dashboard", "server": {"online": true, "last_seen": "…"}, "snapshot": { … }}}
{"type": "event", "event": {"topic": "action", "result": {"id": "…", "status": "done"}}}
```

- `install_request` / `join_request`: the session key's own requests (the
  newest 50 pending, plus changes to them).
- `login` → `approved`: the page loads `GET /web/login`, which claims the
  session (a WebSocket cannot set the cookie).
- `dashboard`: the session's own server (see Server Live Channel).
- `action`: results of actions this session sent.
- `server_time` lets the page correct the time it signs into actions.

### Heartbeat, Caps, Lifetime

- The hub sends a WebSocket ping every 25 s and closes the socket (4408)
  after **2 missed pongs**. Browsers answer pings themselves.
- Caps: 4 sockets per web session, 2 per pending login, 64 per client
  address, and a **global cap of 2,000 live sockets** per hub process,
  browser and server channels together (`live::MAX_LIVE_SOCKETS`). Past any
  of them the upgrade is refused (4429) and the page polls.
- The client address is the TCP peer when the hub itself terminates TLS
  (nobody in front of it names a client, so a client-sent `X-Real-IP` is
  not believed), and in plain HTTP mode (behind the proxy) the `X-Real-IP`
  header set by the proxy (NPM overwrites any client-sent value). Never
  `X-Forwarded-For`, and never used for anything but counting sockets,
  connection attempts, sign-ins and failures (offices and CGNAT share an
  address, hence the generous caps).
- `GET /web/live` attempts: at most 60 per address per minute (429, the
  page polls). A page that sends more than 20 frames (pings and pongs
  included) in 10 s is closed with 4400.
- When the hub's socket to a server is dropped without the server hanging
  up (its send queue is full), the pages of that server get a `dashboard`
  event with `online: false` at once.
- The TLS listener accepts `MAX_LIVE_SOCKETS + 512` connections, so
  ordinary requests still work with every live socket in use.
- The hub reads at most 1 KiB of a browser message
  (`live::MAX_BROWSER_MESSAGE_BYTES`) before closing with 4400; any data
  frame closes the socket anyway.
- Sockets run as tasks on the hub's async runtime, never a thread per
  socket, with small fixed send buffers (a socket whose buffer is full is
  closed with 4000 and the page catches up from `/web/live/state`).
- A socket lives at most 1 hour (4000: reconnect at once).
- Close codes: 4000 reconnect now, 4400 a data frame from the page, 4401
  signed out (reload, don't reconnect), 4408 pongs missing, 4429 too many.
  The page reconnects with backoff (1 s doubling to 60 s) and polls after
  three failed attempts.

### Polling Fallback

`GET /web/live/state` (same cookies and rules as the socket; a GET, no
query string) → 200 `{"server_time": …, "events": [<event>, …]}`: the
current state of everything the socket would push. Poll every 3 s on the
sign-in page and every 10 s elsewhere. Pages without script keep their meta
refresh.

A `GET` from the page's own origin carries no `Origin`, so the poll refuses
only a foreign `Origin` or a `Sec-Fetch-Site` other than `same-origin` /
`none`; the socket needs the exact `Origin`.

## Live Hooks

What `/static/live.<hash>.js` reads. It only sets text, classes,
attributes and `hidden` on these elements, reloads the page, or navigates;
a page without script is complete as rendered. It opens a socket only when
the page has `data-live-server`, `data-live-topic` or `data-live-action`.

- `[data-live-config]` (hidden, rendered for a signed-in page by the script
  block): `data-live-host`, `data-live-server-id` (`key_id`) and
  `data-live-server-name`, used to sign actions.
- `[data-live-server]`: the server's presence. Sets
  `data-live-online="true|false"`, toggles class `on` on `.dot` / `.trust`
  inside, and writes "Connected" / "Not connected" into `[data-live-text]`.
- `[data-live-topic="login"]`: the code page. A `login` event that is not
  `pending` loads `/web/login`.
- `[data-live-topic="dashboard"]`: a dashboard page. The page reloads when
  the snapshot content changes or the first live snapshot is newer than
  `data-live-snapshot`, the timestamp used to render the page. It also
  reloads when the first snapshot fills a page showing
  `data-live-hide-when-snapshot`. Reloads wait for unanswered actions,
  open forms and focused fields, and run at most once per 10 s.
- `[data-live-action-states]`: the Activity pane's rendered action IDs
  and statuses. A new result reloads the page using the dashboard rules.
  The initial socket and fallback poll can replay results already shown.
- `[data-live-topic="install_request"][data-live-request=<id>]`: with
  `data-live-state` (the request pages) a different state reloads; without
  it (a status line) the state is written into `[data-live-text]` and the
  classes `pend` / `ok` follow.
- `[data-live-join=<request id>]`: hidden once that join request is
  answered.
- `[data-live-topic="join_request"][data-live-team][data-live-request]`: a
  team page's waiting line. When this exact join request is `approved` or
  `rejected` the state is written into `[data-live-text]`,
  class `state-pending` is removed and the page reloads (same rules as
  the dashboard).
- `form[data-live-action=<kind>]` with a `csrf` field, one field per
  parameter named as in Website Actions (booleans `true`/`false`, numbers
  in decimal) and `[data-live-action-status]` for the result ("Confirm on
  <server>", "Done", …). The script signs and posts to `/web/actions`.
- `form[action="/web/login"]`: the script adds `browser_key_alg` and
  `browser_key` before it is submitted.

## Server Live Channel

`GET /api/live` upgrades to a WebSocket between a PeckBoard server and the
hub, so install requests, join requests, sign-ins and website actions reach
the server at once instead of on its next poll. Frame types:
`live::HubToServer`, `live::ServerToHub`.

### Handshake

Headers on the upgrade request (nothing in the URL or query string):

| Header              | Value                                        |
| ------------------- | -------------------------------------------- |
| `X-Peck-Key`        | `public_key`                                 |
| `X-Peck-Live-Time`  | Unix time in seconds                         |
| `X-Peck-Live-Nonce` | 32 lowercase hex chars, random per attempt   |
| `X-Peck-Signature`  | base64 Ed25519 signature over the text below |

Signed text (`live::handshake_message`): `"peckboard-live-v1\n" + host +
"\n" + path + "\n" + time + "\n" + nonce + "\n" + public_key`, `host` being
the hub hostname as in the `Host` header, lowercase (a port only when the
URL has one), and `path` the request path, `/api/live`.

The hub, before upgrading:

0. refuses with 429 `rate_limited`, before any other check, a client
   address with 20 failed handshakes (any 401/403 below) in the last 10
   minutes (`live::MAX_FAILED_HANDSHAKES_PER_ADDRESS`) or with
   `live::MAX_SOCKETS_PER_ADDRESS` server sockets already open, and with
   503 when the global socket cap is reached (the server then polls);
1. checks the time is within 60 s of its clock and the nonce is well formed
   (`live::check_handshake_fields`) → else 401 `stale_handshake` with
   `server_time`;
2. checks the signed host is the request's `Host` (and in
   `PECKBOARD_HUB_HOSTS` when set) and the signed path is the request path
   → else 401 `bad_signature`;
3. refuses a nonce in its replay cache for this key (kept 120 s) → 401
   `nonce_invalid`;
4. verifies the signature → 401 `bad_signature`;
5. requires a registered key (`POST /api/register` first) → 403
   `not_registered`; a banned key → 403 `banned`; only then is the nonce
   added to the cache (an unregistered key could otherwise fill it).

No proof of work: registration already paid it. A replayed upgrade fails at
3 within the time window and at 1 after it; a signature for one hub host or
path is useless on another. Once upgraded, frames are routed to and from
the socket only by the key verified here, never by anything inside a frame.

### One Socket per Identity

The hub holds at most one socket per install key. A newly authenticated
socket replaces the old one, which is closed with 4409 (`replaced`). A
server that gets 4409 waits at least 60 s before reconnecting and logs that
another server may be using the same key.

### Frames

Hub → server (at most 64 KiB each):

```json
{"type": "hello", "connection_id": "…", "server_time": "…", "ping_secs": 25, "max_frame_bytes": 262144}
{"type": "install_request", "request": {"id", "kind", "name", "version", "site", "browser", "created_at"}}
{"type": "install_request_closed", "id": "…", "state": "cancelled|expired"}
{"type": "join_request", "team_id": "…", "request_id": "…", "source": "invite|public"}
{"type": "login_pending", "site": "…", "browser": "…", "expires_at": "…"}
{"type": "action", "request": <ActionRequest>}
{"type": "want_dashboard"}
```

- Pushes are hints. The server still reads requests, logs and listings
  through its signed routes and never treats a push as an approval.
- `install_request` has the shape of an entry of
  `GET /api/web/install-requests`; the result is still reported with
  `POST …/result`.
- `join_request` goes to every connected owner/admin server of the team.
- `login_pending` is sent when `POST /web/login` named this server (the
  optional form field `handle`, see below). It carries **no code**: the user
  still types the code their own browser shows, so a stranger's sign-in
  can't be approved with one click. At most 3 per key per 10 minutes.
- `want_dashboard`: a browser of this key is connected and the hub holds no
  snapshot.

Server → hub (at most 256 KiB each, checked by `ServerToHub::parse`):

```json
{"type": "action_result", "result": <ActionResult>}
{"type": "status", "version": "0.1.180", "actions_enabled": true, "allowed": ["rename_assistant", …]}
{"type": "dashboard", "snapshot": <DashboardSnapshot>}
```

- `status` after `hello` and on change; display only (the websites grey out
  what is off). The server still decides every action.
- `dashboard` after `hello`, on `want_dashboard`, and on change (at most
  every 2 s; the hub drops one that comes within 1 s of the last it took):
  `{generated_at, server_label, version, items: [{kind, name,
version, enabled, update_available?}], assistants: [{id, name, job,
color, is_default, origin?, origin_version?, edited?, update_available?,
skills?, notes?}], teams: [{team_id, name, role, members, listed,
requests: [{request_id, label, source, code, created_at}]}],
pending_confirmations}`. An assistant's optional fields say which preset
  (`origin`, its name) and `origin_version` it was installed from, whether
  it was `edited` here, the `update_available` version, and how many
  `skills` and memory `notes` it has; a server that doesn't know them leaves
  them out. Bounded (`live::DashboardSnapshot::validate`):
  1,000 items, 16 assistants, 20 teams, 50 requests per team. `code` is the
  comparison code the server computed (invite verification code or public
  request code). The hub keeps only the newest snapshot per key, **in memory
  only** (never written to disk or logged), drops it when the socket
  closes, and sends it only to that key's own web sessions. A server with
  website actions turned off sends none.

### Heartbeat, Reconnect, Fallback

- The hub sends a WebSocket ping every 25 s and closes the socket (4408)
  after 2 missed pongs. The server drops the socket when it has heard
  nothing (not even a ping) for 75 s.
- Reconnect: wait 1 s, doubling to at most 300 s, ±20 % jitter; the wait
  resets once a socket has stayed up 60 s. After 4409, at least 60 s. After
  `banned`, not until the server restarts.
- While the socket is down the server keeps polling the signed GET routes
  (install requests, join requests) every 60 s, so nothing depends on the
  socket being up.

## Browser Keys

A website action is signed **in the browser** by a key the hub never holds,
so the hub can relay an action but never make one. Types: `actions::
BrowserKey`, `actions::ActionPayload`, `actions::SignedAction`.

### The Key

- Made by the page's script with WebCrypto, **non-extractable**
  (`extractable: false`, usage `sign`), kept in IndexedDB for this origin
  (one key per hub host; a `CryptoKey` survives there without its private
  half ever being readable).
- Algorithm (`alg`): `ed25519` where
  `crypto.subtle.generateKey({name: "Ed25519"}, false, ["sign"])`
  succeeds, else `es256` (ECDSA P-256, signing with SHA-256). `es256` works
  in every current browser and is the **required fallback, notably for
  WebKit** (Safari, every iOS browser), where Ed25519 in WebCrypto is
  missing or unreliable on older versions. A PeckBoard server verifies
  both.
- Public key on the wire: base64url without padding of
  `exportKey("raw", publicKey)` — 65 bytes (`0x04 || x || y`) for `es256`,
  32 bytes for `ed25519`.
- Fingerprint (`BrowserKey::fingerprint`): the first 16 hex chars of
  `sha256("peckboard-browser-key-v1\n" + alg + "\n" + public_key)`, shown
  as `abcd ef01 2345 6789`.

### Binding at Sign-In

1. The sign-in page's script makes the key (or reuses this host's stored
   one) and adds `browser_key_alg` and `browser_key` to the
   `POST /web/login` form. Without script there is no key: that session can
   browse and file install requests, but has no website actions.
2. The code page shows the code **and the key's fingerprint**.
3. `GET /api/web/login/<code>` (signed) adds `browser_key: {alg,
public_key} | null` and `browser_key_fingerprint`. PeckBoard shows the
   fingerprint next to the browser label and asks the user to check it
   matches the one on the sign-in page.
4. `POST /api/web/login/<code>/approve` takes the body
   `{"browser_key_fingerprint": "…" | null}`: what PeckBoard showed. The hub
   refuses (409 `key_mismatch`) when it differs from the pending login's
   key. The answer adds `approval_id` (24 hex).
5. PeckBoard stores the approval: `approval_id`, the browser key, the hub
   host the login started on, when it was approved, when it was last used.
   This record, not anything the hub says later, is what actions are
   checked against. A new approval of a key that an earlier approval still
   holds (the same browser signing in again) revokes the earlier one: one
   browser key, one live approval. Nonces stay used across both.

The approval belongs to the one session claimed from that login, on that
host. A session carried to another site by the handoff has no browser key
(IndexedDB is per origin, and PeckBoard never approved one for it): it can
browse but not act, and says "Sign in on this site to act here".

### What the Browser Signs

`SignedAction`: `{payload, signature}`.

- `payload` is JSON text of `ActionPayload`:
  `{"v": 1, "server": "<key_id>", "host": "<hub host>", "ts": <unix s>,
"nonce": "<32 hex>", "action": {"kind": "…", "params": {…}}}`.
  `server` is the target server's `key_id` (16 hex, from Registration);
  `host` the page's own host, lowercase; `ts` the page clock corrected by
  the hub's `server_time`; `nonce` from `crypto.getRandomValues`.
- `signature`: base64url without padding of the 64-byte signature **over the
  exact UTF-8 bytes of `payload`** (no canonical form to re-create): `r ||
s` as WebCrypto's ECDSA returns it (IEEE P1363, not DER) for `es256`, the
  plain signature for `ed25519`.

## Website Actions

A signed-in website session may act on its own PeckBoard (the key that
approved it; one server per sign-in). A few kinds run **directly** inside a
trusted window; the rest always wait for a confirmation inside PeckBoard.
Kinds, classes and parameter checks: `actions::WebAction`,
`actions::ActionKind` and **the one table `actions::CLASSIFICATION`** in
`peckboard-skill-format` (change it there only).

### Kinds

JSON `{"kind": "<kind>", "params": {…}}`; unknown kinds or parameter fields
are refused.

| Kind                 | Class    | Params                                                                   |
| -------------------- | -------- | ------------------------------------------------------------------------ |
| `rename_assistant`   | direct   | `assistant_id`, `name` (1–24 chars; the name only)                       |
| `approve_join`       | direct\* | `team_id`, `request_id`, `role` (`member`/`admin`); \*`admin`: confirm   |
| `decline_join`       | direct   | `team_id`, `request_id`                                                  |
| `invite`             | direct   | `team_id`, `expires_in_hours` (1–168)                                    |
| `edit_listing`       | direct   | `team_id`, `listed`, `name`, `description`                               |
| `install`            | confirm  | `item_kind` (`skill`/`assistant`), `name`                                |
| `update`             | confirm  | `item_kind`, `name`                                                      |
| `set_enabled`        | confirm  | `name` (a skill), `enabled` (on and off)                                 |
| `edit_assistant_job` | confirm  | `assistant_id`, `job` (1–4000 chars)                                     |
| `remove_skill`       | confirm  | `item_kind`, `name`                                                      |
| `delete_assistant`   | confirm  | `assistant_id`                                                           |
| `remove_member`      | confirm  | `team_id`, `member_key`                                                  |
| `leave_team`         | confirm  | `team_id`                                                                |
| `publish`            | confirm  | `item_kind`, `name`                                                      |
| `unpublish`          | confirm  | `item_kind`, `name`, `version?` (none = all)                             |
| `transfer`           | confirm  | `team_id`, `member_key` (becomes owner; this server steps down to admin) |

Why: a skill and an assistant's job are instructions an agent follows, so
installing, updating, enabling one or changing a job is confirmed in
PeckBoard like any change of what agents are told.

- `install` / `update` never carry a version or text: they come from the
  server's own public source, as for install requests.
- `invite`: the link holds the invite secret, which never goes to the hub
  (see Invites). The result says the invite was made; the link is shown only
  inside PeckBoard.
- `edit_listing`: the server signs the listing and runs `Listing::check_new`
  (`peckboard-team-format`); the action only bounds the text size.
- `approve_join` never grants `owner`. With `role: admin` it is always
  **confirm** (`WebAction::class`; an admin can remove members and invite,
  owner decision 2026-12-01). With `role: member` it runs directly only for
  a request with `source: invite` whose `proof` the server checks against
  its own invite secret (an invite this server made). A public-page request
  has no proof, so the hub's word would be all that names the key: the
  server always holds it for a confirmation in PeckBoard.

### Flow

1. The page builds the `ActionPayload`, signs it with its browser key and
   sends `POST /web/actions` (JSON `{csrf, signed: {payload, signature}}`,
   `Origin` this host, a web session) → 202 `{id, class}` (`class`
   `direct` or `confirm`, a hint for the page only). Refusals: 400
   `bad_origin`, or `bad_request` (malformed; the hub parses the payload
   and runs `validate()` for quick feedback); 403 `signed_out`,
   `bad_csrf`, or `no_browser_key` (a session without an approved key);
   409 `server_offline` when the key has no live socket (actions are never
   queued, so none runs long after it was asked); 429 `rate_limited` after
   30 actions per 10 minutes per session. A form post that is not JSON (no
   script) gets a plain page saying actions need JavaScript.
2. The hub sends `action` with an `ActionRequest`: `{id (24 hex),
approval_id, site, browser, signed}`. It cannot change `signed`.
3. The server answers `action_result` (`ActionResult`: `{id, status, code?,
message?}`). `status`: `waiting_confirm` (held for PeckBoard; a final
   result follows with the same id), `done`, `declined` (the user said no in
   PeckBoard), `refused`, `failed`. `code` for `refused`/`failed`:
   `not_allowed`, `invalid`, `bad_signature`, `expired`, `replayed`,
   `not_found`, `conflict`, `limit`, `internal`. `message`: one plain line,
   at most 300 chars, escaped by the hub.
4. The hub forwards the result to the session's sockets (`action` event) and
   keeps it for an hour for `GET /web/actions/<id>` → `{id, status, code,
message}` (`status` `sent` until the first result). Another session's or
   an unknown id → 404.

### The Server Is the Enforcement Point

The hub relays; it is never trusted to classify, authorise or vouch. For
every `action` the server:

1. runs `ActionRequest::validate()` and looks up `approval_id` in **its
   own** approvals → unknown or revoked: `refused` `not_allowed`;
2. verifies `signed.signature` over the exact `payload` bytes with that
   approval's browser key and algorithm → else `refused` `bad_signature`;
3. only then opens the payload (`SignedAction::open`) and runs
   `ActionPayload::check`: `server` is its own `key_id`, `host` is the host
4. refuses a `nonce` already seen for this browser key (under any of its
   approvals, revoked ones included) in the last 240 s → `refused`
   `replayed`; a new sign-in whose key another live approval already uses
   is refused;
5. takes the class from `CLASSIFICATION` itself (`WebAction::class`, which
   adds the one parameter rule: `approve_join` as `admin` is confirm);
   nothing in a frame can change it;
6. takes the class from `CLASSIFICATION` itself; nothing in a frame can
   change it;
7. runs a **direct** action at once only if website actions are on, the
   kind is on its allow-list (Settings → Marketplace → Website account; all
   direct kinds by
   default), it passes the kind's own rule (e.g. `approve_join` needs a
   checked invite proof), and the approval is inside its **trusted
   window**: until `trusted_until(approved_at, last_used)` = 8 hours after
   the last verified action (sliding), never more than 12 hours after the
   approval, for that browser session on that host. Otherwise it holds the
   action as `waiting_confirm`, like a confirm action;
8. holds every **confirm** action for a confirmation inside PeckBoard,
   saying what it will do in plain words, the site and the browser;
9. applies its usual checks (the item, assistant and team exist, its role in
   the team allows it, its own public source has the item);
10. writes every action to its audit log (time, kind, parameters, site,
    browser, approval, signature result, outcome), shown in Settings →
    Marketplace → Website account, **and** shows a visible notification for
    every website action
    (done, held or refused), not only the log entry.

A verified action moves the approval's `last_used`. "End all website
sessions" in Settings → Marketplace → Website account takes effect
immediately: it revokes every
approval in the server's own records first (so the next action is refused
at step 1 whatever the hub does), then ends the website sessions with
`DELETE /api/web/sessions`.

**What this protects against, and what not.** A hub that is broken into,
or anyone who can inject frames, cannot make an action: it has no browser
key, and a captured one is bound to one server, one host, a time and a
nonce. It can drop or delay actions, and show wrong things on its pages.
The limit is the page script itself: the hub serves it, so a hub that
serves a malicious script to a user signing in could make a key of its own
and show its fingerprint. The CSP pins the script by hash and the
fingerprint check makes a swap between browser and PeckBoard visible, but
the sign-in page is as trustworthy as the hub that serves it. Even then the
direct kinds delete nothing and change no agent instructions, everything
is in the audit log, and the confirm kinds always need a click inside
PeckBoard.

### Additions to Website Sign-In

- `POST /web/login` takes optional form fields: `handle` (when it names a
  registered, connected key, the hub pushes `login_pending` to it) and
  `browser_key_alg` + `browser_key` (see Browser Keys). The rest of the flow
  is unchanged.
- `GET /api/web/login/<code>` adds `browser_key` and
  `browser_key_fingerprint`; `POST /api/web/login/<code>/approve` takes
  `{browser_key_fingerprint}` and returns `approval_id` (Binding at
  Sign-In).
- A `POST …/approve` body without a `browser_key_fingerprint` key (an
  older PeckBoard sends none) still signs the browser in, but binds no
  browser key: that session has no website actions.

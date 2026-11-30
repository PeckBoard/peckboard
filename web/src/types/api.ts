// API contract types matching the backend schema

export interface Folder {
  id: string
  name: string
  path: string
  created_at: string
}

export interface Session {
  id: string
  name: string
  folder_id: string
  model: string | null
  effort: string | null
  is_worker: boolean
  project_id: string | null
  card_id: string | null
  conversation_id: string | null
  created_at: string
  last_activity: string
  is_expert: boolean
  expert_kind: string | null
  knowledge_summary: string | null
  knowledge_area: string | null
  scope_path: string | null
  /** Cost-aware model auto-switch opt-in. null = inherit the default (ON
   *  for worker sessions, OFF for chats); true/false forces it. */
  model_autoswitch?: boolean | null
  is_permanent: boolean
  /** Temporary session — deleted automatically when the last tab pointing
   *  at it is closed. Cleared by the "Keep session" action. */
  is_temp: boolean
  repeating_task_id: string | null
  /** Target model while a provider/account handover is mid-flight; null otherwise. */
  handover_to_model?: string | null
  /** Run-id watermark for the in-flight handover's doc turn — backend-only
   *  staleness guard for completions; null when no handover is parked. */
  handover_run_id?: number | null
  /** Handover doc awaiting the incoming model's first turn; null otherwise. */
  pending_handover_doc?: string | null
  /** Latest context-window occupancy (tokens) from the session's usage
   *  rows — present on GET /api/sessions/:id only; live updates arrive via
   *  streamed `agent-usage` events. */
  context_tokens?: number
  /** Named system prompt to inject at the top of the context. */
  system_prompt_name?: string | null
  /** Subagent sessions only: when its completion was reported to the
   *  parent. null while the subagent is still running. */
  subagent_completed_at?: string | null
  /** Set when the session's card run finished — the transcript is kept
   *  read-only and new messages are rejected (HTTP 409 `session_sealed`). */
  sealed_at?: string | null
  /** Why the run was sealed (e.g. the card advanced or was reviewed). */
  sealed_reason?: string | null
}

/** Token/cost preview for a recovery-mode account/provider switch.
 *  `tokens` is the input the incoming model will see on its first turn
 *  (transcript + wrapper), not including the user's next message. */
export interface RecoveryPreview {
  tokens: number
  chars: number
  est_cost_usd: number
  context_window: number
  fits: boolean
  from_model: string
  to_model: string
}

export type RepeatingScheduleKind = 'interval' | 'daily' | 'weekly' | 'monthly' | 'once'

export interface RepeatingTask {
  id: string
  name: string
  description: string
  folder_id: string
  prompt: string
  schedule_kind: RepeatingScheduleKind
  /** JSON-encoded schedule value; see backend Schedule::parse. */
  schedule_value: string
  model: string | null
  effort: string | null
  enabled: boolean
  next_run_at: string | null
  last_run_at: string | null
  created_at: string
  updated_at: string
  /** IANA zone name (e.g. "America/New_York"). `null` means UTC. */
  timezone: string | null
  /** `'assistant'` = the Assistant performs each run; `null` = a fresh session. */
  target?: 'assistant' | null
  /** With `target: 'assistant'`: which assistant performs it; `null` = the
   *  default one. */
  assistant_id?: string | null
  /** The owning assistant's name; `null` for a session task, or when the
   *  server does not say. */
  assistant_name?: string | null
  /** The assistant named by `assistant_id` was deleted: the default one
   *  performs the task until another is chosen. */
  assistant_missing?: boolean
}

/** Where a repeating task's runs happen (the `target` sent to the API). */
export type RepeatingTaskTarget = 'session' | 'assistant'

export type RepeatingTaskRunStatus =
  | 'spawned'
  | 'already_running'
  | 'throttled'
  | 'failed'
  | 'corrupt_schedule'
  | 'consumed_once'
export type RepeatingTaskRunTrigger = 'scheduler' | 'manual'

export interface RepeatingTaskRun {
  id: string
  task_id: string
  session_id: string | null
  started_at: string
  status: RepeatingTaskRunStatus
  trigger: RepeatingTaskRunTrigger
  detail: string | null
}

/** A card waiting for a provider usage limit to reset. */
export interface LimitWait {
  card_id: string
  /** The model id the hold stops. */
  model: string
  /** RFC 3339 UTC reset time. */
  until: string
  /** The provider's own notice. */
  reason: string
}
/** One pause or resume of a project, and who made it. */
export interface ProjectStatusEntry {
  id: string
  project_id: string
  action: 'paused' | 'resumed'
  /** A signed-in person, an agent session, or the server itself. */
  actor_kind: 'user' | 'session' | 'system'
  /** User id or session id; null for the system. */
  actor_id: string | null
  /** Username or session name as it was at the time. */
  actor_name: string
  /** RFC 3339 UTC. */
  at: string
}
export interface Project {
  id: string
  name: string
  context: string
  folder_id: string
  worker_count: number
  status: string
  workflow: string
  model: string | null
  effort: string | null
  parallel_instructions: boolean
  auto_notify_changes: boolean
  worker_communication: boolean
  worktree_isolation: boolean
  created_at: string
  last_accessed_at: string
  /** Optional note on why the project is paused. Pausing is user-only;
   *  projects paused by older releases may still carry an automatic
   *  reason. Cleared on resume. */
  pause_reason: string | null
  budget_usd_cents: number | null
  budget_period: 'daily' | 'weekly' | 'monthly' | null
  /** Derived server-side: the spend cap is reached for the current
   *  window, so no new workers start (running ones finish). The project
   *  itself stays active. */
  budget_exhausted?: boolean
  /** Cards the orchestrator is holding back until a provider usage limit
   *  resets. Older servers omit it. */
  limit_waits?: LimitWait[]
  /** The newest pause or resume and who made it. Null for a project whose
   *  status never changed since this was recorded; older servers omit it. */
  last_status_change?: ProjectStatusEntry | null
  /** Cards pass through a `review` step — a fresh session verifies the
   *  work — before landing in Done. */
  review_enabled: boolean
  /** Reviewer model / effort; null = same as the project's. */
  review_model: string | null
  review_effort: string | null
}

export interface Plan {
  id: string
  session_id: string
  card_id: string | null
  project_id: string | null
  title: string
  markdown: string
  /** proposed | commenting | revising | approved | implementing | implemented | reviewed */
  status: string
  version: number
  created_at: string
  updated_at: string
}
export interface Card {
  id: string
  project_id: string
  title: string
  description: string
  step: string
  priority: number
  workflow: string
  model: string | null
  effort: string | null
  worker_session_id: string | null
  last_worker_session_id: string | null
  handoff_context: string | null
  blocked: boolean
  block_reason: string | null
  /** Latest context-window occupancy (tokens) of the card's worker session,
   *  seeded by the cards fetch; live updates ride the streamed `agent-usage`
   *  events. Absent for terminal cards and cards without a worker session. */
  context_tokens?: number
  /** Error text of the worker session's most recent failed agent turn
   *  (crash or errored completion, e.g. an expired login), seeded by the
   *  cards fetch; live updates ride the streamed `agent-end` events.
   *  Absent when the latest turn didn't fail. */
  last_worker_error?: string
  /** Machine classification of `last_worker_error` (e.g. 'auth_expired'). */
  last_worker_error_kind?: string
  /** Cost-aware model auto-switch opt-in for this card's workers. null =
   *  inherit the default (ON — cards spawn workers); true/false forces it. */
  model_autoswitch?: boolean | null
  depends_on?: string[]
  created_at: string
  updated_at: string
  completed_at: string | null
  /** Named system prompt to inject at the top of this card's worker context. */
  system_prompt_name?: string | null
  /** Why this card's git worktree is still unmerged ('dirty' | 'conflict' |
   *  'cleanup_failed' | 'worktree_missing'); null when there is nothing pending. Survives a
   *  restart — the transcript's "Retry merge" re-runs the merge + cleanup. */
  worktree_unmerged_reason?: string | null
  /** Git stderr / status output behind `worktree_unmerged_reason`. */
  worktree_unmerged_detail?: string | null
  /** Latest review run's summary (markdown); null until a review finishes. */
  review_summary?: string | null
  review_verdict?: ReviewVerdict | null
  reviewed_at?: string | null
  /** Model of the latest review run; null until a review has run. */
  reviewer_model?: string | null
  /** Number of agent runs (work + review) recorded for this card. */
  session_count?: number
}

export type ReviewVerdict = 'pass' | 'changes_requested'

export type CardRunOutcome =
  | 'advanced'
  | 'finished'
  | 'reviewed'
  | 'changes_requested'
  | 'stopped'
  | 'moved'
  | 'moved_to_backlog'
  | 'moved_to_todo'
  | 'wont_do'
  | 'crashed'
  | 'superseded'

/** One agent run on a card — GET /api/projects/:pid/cards/:cid/sessions. */
export interface CardSessionRun {
  id: string
  card_id: string
  session_id: string
  session_name: string | null
  /** False when the session (and its transcript) was deleted. */
  session_exists: boolean
  sealed: boolean
  step: string
  role: 'work' | 'review'
  model: string | null
  started_at: string
  ended_at: string | null
  /** A `CardRunOutcome`; null while the run is live. Typed loosely so a
   *  newer backend outcome still renders (as a neutral chip). */
  outcome: string | null
  summary: string | null
}

export interface Event {
  id: string
  session_id: string
  seq: number
  ts: number
  kind: string
  data: Record<string, unknown>
}

export interface User {
  id: string
  username: string
  email: string | null
  role: string
  created_at: string
  updated_at: string
}

export interface AuthSession {
  id: string
  user_id: string
  created_at: number
  expires_at: number
  last_used_at: number | null
  user_agent: string | null
  ip_address: string | null
}

/** One user-defined environment variable injected into the commands agents
 * run (never into the agent process; console output is masked).
 * Encrypted rows expose metadata only — `value` is null and the ciphertext
 * never reaches the client. */
export interface EnvVar {
  id: string
  name: string
  encrypted: boolean
  encrypted_by: string | null
  encrypted_by_username: string | null
  folder_id: string | null
  folder_name: string | null
  value: string | null
  created_at: string
  updated_at: string
}

/** One SSH key held in the vault. Metadata only — the encrypted private
 * key and its passphrase never leave the server, so there is no field for
 * them here; `has_passphrase` is the only thing the client learns about
 * the passphrase. `public_key` is the line a user pastes into a server's
 * `authorized_keys`. */
export interface SshKey {
  id: string
  name: string
  key_type: string
  fingerprint: string
  public_key: string
  has_passphrase: boolean
  created_at: string
  updated_at: string
}

/** One agent-managed variable: agents read AND write these via the
 *  list_variables / set_variable / delete_variable tools. Values are plain
 *  (not secret); a folder-scoped row shadows a global one with the same
 *  name. */
export interface AgentVar {
  id: string
  name: string
  value: string
  folder_id: string | null
  folder_name: string | null
  created_at: string
  updated_at: string
}

/** How a Claude account stores its credential — selects the env var the
 *  spawned CLI authenticates through. */
export type ClaudeAccountKind = 'api_key' | 'oauth_token'

/** How close an account is to its budget; mirrors the backend `WarnLevel`. */
export type WarnLevel = 'none' | 'ok' | 'warning' | 'critical' | 'exceeded'

export interface ClaudeAccountUsage {
  total_tokens: number
  est_cost_usd: number
  turns: number
  /** Fraction of budget consumed (max of token/cost), or null if no budget. */
  used_fraction: number | null
  level: WarnLevel
}

/** One subscription plan-usage bucket (the `claude /usage` numbers):
 *  percent of the enforced limit consumed, and when the bucket resets. */
export interface PlanBucket {
  utilization: number
  resets_at: string | null
}

/** The stable buckets the plan-usage endpoint reports. */
export interface PlanUsageBuckets {
  five_hour: PlanBucket | null
  seven_day: PlanBucket | null
  seven_day_sonnet: PlanBucket | null
  seven_day_opus: PlanBucket | null
}

/** Cached plan usage for one login (`default` = host login, else account
 *  id). `usage` is the last good snapshot; `last_error` is set when the
 *  most recent refresh failed (the snapshot may then be stale). */
export interface PlanUsageEntry {
  usage: PlanUsageBuckets | null
  fetched_at: number | null
  last_error: string | null
}

/** Per-login plan usage keyed by `default` or account id. */
export type PlanUsageMap = Record<string, PlanUsageEntry>
/** One logged-in Claude/Anthropic account. The credential itself is never
 *  returned — only a masked `credential_hint`. */
export interface ClaudeAccount {
  id: string
  name: string
  kind: ClaudeAccountKind
  credential_hint: string
  config_dir: string | null
  budget_window_hours: number | null
  budget_limit_usd: number | null
  budget_limit_tokens: number | null
  warn_threshold: number
  critical_threshold: number
  created_at: number
  updated_at: number
  usage: ClaudeAccountUsage
}

/** A finished browser login (`claude setup-token` equivalent): the pasted
 *  `code#state` plus the PKCE material from `login/start`. The server
 *  exchanges it for the long-lived token, so the token never reaches here. */
export interface ClaudeLogin {
  code: string
  verifier: string
  state: string
}

/** The authorize URL + PKCE material returned by `POST
 *  /api/claude-accounts/login/start`. */
export interface ClaudeLoginStart {
  url: string
  verifier: string
  state: string
}

/** Body for creating/updating a Claude account. On update, an empty/omitted
 *  `credential` leaves the stored secret untouched. When `login` is set, the
 *  server exchanges it for the credential and the account is `oauth_token`. */
export interface ClaudeAccountInput {
  name: string
  kind: ClaudeAccountKind
  credential: string
  login?: ClaudeLogin
  budget_window_hours: number | null
  budget_limit_usd: number | null
  budget_limit_tokens: number | null
  warn_threshold: number
  critical_threshold: number
}

/** How a Grok account authenticates the spawned CLI: `device` is a browser
 *  device-code sign-in (`grok login --device-auth`); `api_key` injects an
 *  `XAI_API_KEY`. */
export type GrokAccountKind = 'device' | 'api_key'

export interface GrokAccountUsage {
  total_tokens: number
  est_cost_usd: number
  turns: number
  used_fraction: number | null
  level: WarnLevel
}

/** One Grok/xAI account. The credential is never returned; `authenticated`
 *  reports whether a device account has finished its browser sign-in (or an
 *  api_key account has a key set). */
export interface GrokAccount {
  id: string
  name: string
  kind: GrokAccountKind
  authenticated: boolean
  config_dir: string | null
  budget_window_hours: number | null
  budget_limit_usd: number | null
  budget_limit_tokens: number | null
  warn_threshold: number
  critical_threshold: number
  created_at: number
  updated_at: number
  usage: GrokAccountUsage
}

/** The device-login URL returned by `POST /api/grok-accounts/{id}/login/start`.
 *  The user opens it and authorises in the browser; the `grok` CLI completes
 *  the sign-in on the server side. */
export interface GrokLoginStart {
  url: string
}

/** Body for creating/updating a Grok account. `credential` is only meaningful
 *  for an `api_key` account; on update an empty/omitted value keeps the key. */
export interface GrokAccountInput {
  name: string
  kind: GrokAccountKind
  credential: string
  budget_window_hours: number | null
  budget_limit_usd: number | null
  budget_limit_tokens: number | null
  warn_threshold: number
  critical_threshold: number
}
/** How a Kimi account authenticates the spawned CLI: `device` is a browser
 *  device-code sign-in (`kimi login`); `api_key` is a Moonshot AI key baked
 *  into the account's own config (and injected as `KIMI_API_KEY`). */
export type KimiAccountKind = 'device' | 'api_key'

export interface KimiAccountUsage {
  total_tokens: number
  est_cost_usd: number
  turns: number
  used_fraction: number | null
  level: WarnLevel
}

/** One Moonshot AI / Kimi Code account. The credential is never returned;
 *  `authenticated` reports whether a device account has finished its browser
 *  sign-in (or an api_key account has a key set). */
export interface KimiAccount {
  id: string
  name: string
  kind: KimiAccountKind
  authenticated: boolean
  config_dir: string | null
  budget_window_hours: number | null
  budget_limit_usd: number | null
  budget_limit_tokens: number | null
  warn_threshold: number
  critical_threshold: number
  created_at: number
  updated_at: number
  usage: KimiAccountUsage
}

/** The device-login URL returned by `POST /api/kimi-accounts/{id}/login/start`.
 *  The user opens it and authorises in the browser; the `kimi` CLI completes
 *  the sign-in on the server side. */
export interface KimiLoginStart {
  url: string
}

/** Body for creating/updating a Kimi account. `credential` is only meaningful
 *  for an `api_key` account; on update an empty/omitted value keeps the key. */
export interface KimiAccountInput {
  name: string
  kind: KimiAccountKind
  credential: string
  budget_window_hours: number | null
  budget_limit_usd: number | null
  budget_limit_tokens: number | null
  warn_threshold: number
  critical_threshold: number
}

/** How a Codex account authenticates the spawned CLI: ChatGPT device-code
 *  sign-in (`codex login --device-auth`). API-key login is not offered. */
export type CodexAccountKind = 'device'

export interface CodexAccountUsage {
  total_tokens: number
  est_cost_usd: number
  turns: number
  used_fraction: number | null
  level: WarnLevel
}

/** One OpenAI Codex CLI account. The credential is never returned;
 *  `authenticated` reports whether ChatGPT sign-in has finished. */
export interface CodexAccount {
  id: string
  name: string
  kind: CodexAccountKind
  authenticated: boolean
  config_dir: string | null
  budget_window_hours: number | null
  budget_limit_usd: number | null
  budget_limit_tokens: number | null
  warn_threshold: number
  critical_threshold: number
  created_at: number
  updated_at: number
  usage: CodexAccountUsage
}

/** Device-login URL + one-time code from
 *  `POST /api/codex-accounts/{id}/login/start`. The user opens the URL,
 *  enters the code, and the `codex` CLI completes sign-in on the server. */
export interface CodexLoginStart {
  url: string
  user_code: string
}

/** Body for creating/updating a Codex account. Kind is always ChatGPT
 *  device sign-in. */
export interface CodexAccountInput {
  name: string
  kind: CodexAccountKind
  budget_window_hours: number | null
  budget_limit_usd: number | null
  budget_limit_tokens: number | null
  warn_threshold: number
  critical_threshold: number
}

export interface PushSubscription {
  endpoint: string
  p256dh: string
  auth_key: string
  created_at: string
}

export interface QueuedMessage {
  /** Per-message handle for the force ("send now") and remove routes. */
  id: number
  session_id: string
  text: string
  queued_at: string
  model?: string | null
  effort?: string | null
}

/** A message another session sent a chat while the user was talking to it,
 *  held by focus mode (`GET /api/sessions/:id/held`). */
export interface HeldMessage {
  id: string
  session_id: string
  source_session_id: string | null
  source_name: string
  text: string
  created_at: string
}

export interface Announcement {
  id: string
  kind: string
  title: string
  message: string
  detail: string | null
  created_at: string
}

// Common API response types
export interface ApiError {
  error: string
}

export interface HealthResponse {
  ok: boolean
}

/** `GET /api/settings/tls` — mirrors `tls_status_json` in
 *  `src/routes/settings.rs`. The mutating TLS routes answer with the
 *  same shape on success. */
export interface TlsStatus {
  https_enabled: boolean
  https_port: number
  /** What the HTTPS listener is serving. */
  source: 'self-signed' | 'uploaded' | 'none'
  /** Hostnames and IPs the certificate is valid for. */
  sans: string[]
  /** Certificate expiry (RFC 3339), if a certificate is loaded. */
  not_after: string | null
  /** Why TLS failed at startup, if it did. */
  error: string | null
  /** Managed certificates, picked per hostname by SNI. Absent on older
   *  servers. */
  certificates?: TlsCertificate[]
  /** Saved DNS-provider credentials for ACME DNS-01. */
  dns_credentials?: DnsCredential[]
  /** DNS providers this server can drive, with their credential fields. */
  dns_providers?: DnsProviderSpec[]
}

/** One managed certificate (`tls_certificates` row). */
export interface TlsCertificate {
  id: string
  source: 'acme' | 'uploaded'
  domains: string[]
  dns_credential_id: string | null
  acme_email: string | null
  staging: boolean
  status: 'pending' | 'issued' | 'error'
  error: string | null
  not_after: string | null
  created_at: string
  updated_at: string
}

/** A saved DNS-provider credential. Secret field values arrive masked. */
export interface DnsCredential {
  id: string
  provider: string
  label: string
  fields: Record<string, string>
  created_at: string
}

export interface DnsProviderField {
  key: string
  label: string
  secret: boolean
  required: boolean
  help: string
}

export interface DnsProviderSpec {
  id: string
  name: string
  docs_url: string
  fields: DnsProviderField[]
}
// ── Usage dashboard ──────────────────────────────────────────────────
// Mirrors the Rust contract in `src/routes/usage/mod.rs` (and the cost
// model in `src/routes/usage/cost.rs`). snake_case throughout, matching
// the backend's bare serde field names. Cost figures (`est_cost`) are USD;
// `*_ts` / `bucket_ts` fields are epoch milliseconds.

/** What an `EntityUsage` row aggregates over. */
export type UsageEntityKind = 'session' | 'project' | 'card' | 'expert'

/** What kind of operation an `OperationCost` attributes spend to. */
export type UsageOperationKind = 'file_update' | 'file_read' | 'ask_expert' | 'qa'

/** USD-per-million-token rates for one model, by token kind, as advertised
 *  by the running binary's cost table. */
export interface ModelRates {
  input_per_mtok: number
  output_per_mtok: number
  cache_read_per_mtok: number
  cache_creation_per_mtok: number
}

/** The per-model rate table from `GET /api/usage/costs`, keyed by bare
 *  model id. Fetch once at boot and cache it; never hardcode rates on the
 *  client — price trends with `tokenCost` from `util/cost` so the numbers
 *  match the backend's `est_cost`. */
export interface CostTable {
  rates: Record<string, ModelRates>
}

/** Token totals + estimated cost for one entity (session/project/card/
 *  expert). */
export interface EntityUsage {
  id: string
  name: string
  kind: UsageEntityKind
  input_tokens: number
  output_tokens: number
  cache_read_tokens: number
  cache_creation_tokens: number
  /** Provider-reported turn total. Overlaps the four billed slices, so it
   *  is a display roll-up only and is never re-priced. NOT what the
   *  dashboard labels “Billed Tokens” — that is the sum of the four slices
   *  (`billedTokens` in `util/cost`, `SessionUsage.total_tokens_used` on the
   *  wire). The two fields differ, so mixing them made a header card that
   *  did not add up to its panel rows; display code must pick the billed
   *  sum. */
  total_tokens: number
  /** Latest context-window occupancy snapshot for the entity. */
  context_tokens: number
  /** Estimated cost in USD, computed by the backend from the cost table. */
  est_cost: number
  /** Owning project id — present (non-null) only for `kind: 'card'` rows, so
   *  the cards panel can filter to a selected project; `null`/absent for
   *  session/project/expert kinds. Optional so consumers that never read it
   *  are unaffected. */
  project_id?: string | null
}

/** A session row: `EntityUsage` plus its explicit lifetime totals, its
 *  configured model, and role flags (so the dashboard can split chats /
 *  workers / experts and route to the right detail page). For session rows
 *  `project_id` is the owning project, when any. */
export interface SessionUsage extends EntityUsage {
  /** Sum of the four billed slices over the session's lifetime. THIS is the
   *  field behind every “Billed Tokens” figure on the dashboard — header
   *  card, session rows and session detail all use it (via `billedTokens`
   *  for the entity rollups, which carry no `total_tokens_used`), so the
   *  panel rows reconcile with the header. `total_tokens` is the
   *  provider-reported roll-up and is never displayed under that label. */
  total_tokens_used: number
  total_context_tokens: number
  /** The model the session runs on (`sessions.model`), `null` when unset.
   *  Sizes the context gauge via `contextWindowInfo` — without it every row
   *  would be measured against the 200K default. */
  model: string | null
  is_worker: boolean
  is_expert: boolean
}

/** One model's share of a multi-model turn. Mirrors `TurnModelUsage` in
 *  `src/routes/usage/turns.rs`. */
export interface TurnModelUsage {
  model: string | null
  input_tokens: number
  output_tokens: number
  cache_read_tokens: number
  cache_creation_tokens: number
  total_tokens: number
}

/** One turn ("prompt") of a session, from
 *  `GET /api/usage/sessions/{id}/turns`. Mirrors `TurnUsage` in
 *  `src/routes/usage/turns.rs`. */
export interface TurnUsage {
  turn_seq: number | null
  /** End-of-turn timestamp (epoch ms). */
  ts: number
  /** The turn's main model; per-model slices live in `models` when the
   *  turn used more than one. */
  model: string | null
  /** Per-model breakdown; populated only when the turn used >1 model. */
  models: TurnModelUsage[]
  input_tokens: number
  output_tokens: number
  cache_read_tokens: number
  cache_creation_tokens: number
  total_tokens: number
  /** Context-window occupancy at the end of this turn. */
  context_tokens: number
  est_cost: number
  /** Snippet of the user prompt that started the turn, when one exists. */
  prompt: string | null
  /** Distinct files `Read` during the turn — what its cache-read tokens were
   *  spent re-loading. */
  files_read: string[]
  /** Distinct files edited during the turn. */
  files_edited: string[]
}

/** Cost attributed to a single operation — one file update, one
 *  `ask_expert` round-trip, or one question/answer combination. `ref_id`
 *  points at the underlying thing (file path, expert id, decision id). */
export interface OperationCost {
  kind: UsageOperationKind
  ref_id: string
  label: string
  tokens: number
  est_cost: number
  ts: number
}

/** One point in a usage time-series. `bucket_ts` is the epoch-ms bucket
 *  start. */
export interface TrendPoint {
  bucket_ts: number
  tokens: number
  est_cost: number
}

/** A named time-series for one entity — e.g. `metric: 'tokens'` or
 *  `'cost'` over time. */
export interface TrendSeries {
  metric: string
  entity_id: string
  points: TrendPoint[]
}

/** Install-wide token + cost totals, summed across every entity. */
export interface UsageTotals {
  input_tokens: number
  output_tokens: number
  cache_read_tokens: number
  cache_creation_tokens: number
  total_tokens: number
  context_tokens: number
  est_cost: number
}

/** Single-fetch envelope for the whole usage dashboard view: totals, the
 *  per-entity breakdowns, the per-operation cost list, and the trend
 *  series the charts render. */
export interface UsageDashboard {
  totals: UsageTotals
  sessions: SessionUsage[]
  projects: EntityUsage[]
  cards: EntityUsage[]
  experts: EntityUsage[]
  operations: OperationCost[]
  trends: TrendSeries[]
}

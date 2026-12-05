import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Worker capacity during the automatic handoff from one step to the next.
 *
 * `finish_card` clears the card's worker assignment while the worker's turn
 * is still running. The turn that closed the step must still use the
 * project's worker slot until it exits (or 60 s pass). Otherwise the next
 * admission pass sees a free slot, skips the review (its implementer is
 * still running) and starts backlog work instead.
 *
 * `mock:mcp` runs every ```mcp block in its prompt. The per-step workflow
 * instructions make each worker call `finish_card` and then keep its turn
 * open with a short `run_command sleep`, which is the winding-down window
 * under test. All holds stay well below the 60 s handoff limit.
 *
 *   1. Cap 1, review on: card B stays in Backlog while A's implementer winds
 *      down (A in Review), A's reviewer gets the slot first, B stays queued
 *      while that reviewer winds down after moving A to Done, and B starts
 *      once it exits.
 *   2. Cap 1, review off: `finish_card` moves A straight to Done (terminal
 *      closure); B stays queued until A's implementer exits.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'

/** How long each worker keeps its turn open after closing its step. */
const HOLD_SECS = 10

type Auth = Record<string, string>

type CardRow = {
  id: string
  title: string
  step: string
  worker_session_id: string | null
  last_worker_session_id: string | null
}

async function authenticate(request: APIRequestContext): Promise<{ token: string; auth: Auth }> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  return { token, auth: { Authorization: `Bearer ${token}` } }
}

async function loadAt(page: Page, token: string, route: string) {
  await page.addInitScript((injectedToken) => {
    localStorage.setItem('peckboard_token', injectedToken)
  }, token)
  await page.goto(route)
}

const mcp = (tool: string, args: Record<string, unknown>) =>
  '```mcp\n' + JSON.stringify({ tool, args }) + '\n```'

/** Close the step, then keep the turn running for HOLD_SECS. */
const closeThenHold = (summary: string) =>
  [
    mcp('finish_card', { summary }),
    mcp('run_command', {
      command: 'sleep',
      args: [String(HOLD_SECS)],
      reason: 'e2e: keep the turn open after closing the step',
      timeout_secs: 60,
    }),
  ].join('\n')

async function createProject(
  request: APIRequestContext,
  auth: Auth,
  suffix: string,
  data: Record<string, unknown>,
): Promise<string> {
  const stamp = Date.now()
  const folderPath = mkdtempSync(path.join(tmpdir(), `peckboard-e2e-handoff-${suffix}-`))
  const folderRes = await request.post('/api/folders', {
    headers: auth,
    data: { name: `e2e-handoff-${suffix}-${stamp}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  const folder = (await folderRes.json()) as { id: string }
  const projectRes = await request.post('/api/projects', {
    headers: auth,
    data: {
      name: `handoff ${suffix} ${stamp}`,
      folder_id: folder.id,
      workflow: 'task',
      worker_count: 1,
      model: 'mock:mcp',
      ...data,
    },
  })
  expect(projectRes.ok(), `create project failed: ${await projectRes.text()}`).toBeTruthy()
  return ((await projectRes.json()) as { id: string }).id
}

async function setInstructions(
  request: APIRequestContext,
  auth: Auth,
  projectId: string,
  step: string,
  instructions: string,
) {
  const res = await request.put(`/api/projects/${projectId}/workflow-instructions`, {
    headers: auth,
    data: { workflow_id: 'task', step, instructions },
  })
  expect(res.ok(), `set ${step} instructions failed: ${await res.text()}`).toBeTruthy()
}

async function createCard(
  request: APIRequestContext,
  auth: Auth,
  projectId: string,
  title: string,
): Promise<string> {
  const res = await request.post(`/api/projects/${projectId}/cards`, {
    headers: auth,
    data: { title, description: 'Handoff capacity e2e.', step: 'backlog', priority: 1 },
  })
  expect(res.ok(), `create card ${title} failed: ${await res.text()}`).toBeTruthy()
  return ((await res.json()) as { id: string }).id
}

async function cardById(
  request: APIRequestContext,
  auth: Auth,
  projectId: string,
  cardId: string,
): Promise<CardRow> {
  const res = await request.get(`/api/projects/${projectId}/cards`, { headers: auth })
  expect(res.ok()).toBeTruthy()
  const card = ((await res.json()) as CardRow[]).find((c) => c.id === cardId)
  expect(card, `card ${cardId} exists`).toBeTruthy()
  return card!
}

/** Derived session status: working / tool-active / questioning / idle / … */
async function sessionStatus(
  request: APIRequestContext,
  auth: Auth,
  sessionId: string,
): Promise<string> {
  const res = await request.get(`/api/sessions/${sessionId}/status`, { headers: auth })
  expect(res.ok()).toBeTruthy()
  return ((await res.json()) as { status?: string }).status ?? 'unknown'
}

const isActive = (status: string) =>
  status === 'working' || status === 'tool-active' || status === 'questioning'

/**
 * Sample until `done` holds, asserting `invariant` on every sample. Returns
 * the sample that satisfied `done`.
 */
async function sampleUntil<T>(
  label: string,
  sample: () => Promise<T>,
  done: (s: T) => boolean,
  invariant: (s: T) => void,
  timeoutMs: number,
): Promise<T> {
  const deadline = Date.now() + timeoutMs
  let last: T | undefined
  while (Date.now() < deadline) {
    last = await sample()
    invariant(last)
    if (done(last)) return last
    await new Promise((r) => setTimeout(r, 250))
  }
  throw new Error(`timed out waiting for ${label}; last sample: ${JSON.stringify(last)}`)
}

function column(page: Page, label: string) {
  return page.locator('.kanban-column').filter({
    has: page.locator('.kanban-column-header h3', { hasText: new RegExp(`^${label}$`) }),
  })
}

/** Stop new spawns and any still-running worker so later specs start clean. */
async function quiesce(
  request: APIRequestContext,
  auth: Auth,
  projectId: string,
  cardIds: string[],
) {
  await request.put(`/api/projects/${projectId}`, { headers: auth, data: { worker_count: 0 } })
  for (const id of cardIds) {
    await request.post(`/api/projects/${projectId}/cards/${id}/stop`, { headers: auth })
  }
}

// Workers keep sleeping after a failed assertion; stop them so later specs
// start clean.
let cleanup: (() => Promise<void>) | null = null
test.afterEach(async () => {
  await cleanup?.()
  cleanup = null
})

test('backlog waits while the implementer winds down; review gets the slot first', async ({
  request,
  page,
}) => {
  test.setTimeout(120_000)
  const { token, auth } = await authenticate(request)
  const projectId = await createProject(request, auth, 'review', {})
  const cardIds: string[] = []
  cleanup = () => quiesce(request, auth, projectId, cardIds)
  await setInstructions(request, auth, projectId, 'in_progress', closeThenHold('Implemented.'))
  await setInstructions(request, auth, projectId, 'review', closeThenHold('Reviewed, all good.'))

  const a = await createCard(request, auth, projectId, 'Handoff A')
  cardIds.push(a)

  // A's implementer closes its step and keeps running.
  const reviewA = await sampleUntil(
    'A to reach Review',
    () => cardById(request, auth, projectId, a),
    (c) => c.step === 'review',
    () => {},
    30_000,
  )
  const implementer = reviewA.last_worker_session_id
  expect(implementer, 'implementer recorded on A').toBeTruthy()

  const b = await createCard(request, auth, projectId, 'Handoff B')
  cardIds.push(b)

  type Sample = { a: CardRow; b: CardRow; implementer: string }
  const sample = async (): Promise<Sample> => ({
    a: await cardById(request, auth, projectId, a),
    b: await cardById(request, auth, projectId, b),
    implementer: await sessionStatus(request, auth, implementer!),
  })
  const bQueued = (s: Sample) => {
    expect(s.b.step, `B must stay queued: ${JSON.stringify(s)}`).toBe('backlog')
    expect(s.b.worker_session_id, `B must have no worker: ${JSON.stringify(s)}`).toBeNull()
  }

  // Phase 1: the implementer is still running, so its slot is taken. One
  // sample must land inside this window for the check to mean anything.
  const windDown = await sample()
  expect(isActive(windDown.implementer), 'B was created while the implementer still ran').toBe(true)
  bQueued(windDown)

  // The board shows A in Review and B queued in Backlog meanwhile.
  await loadAt(page, token, `/projects/${projectId}`)
  await expect(column(page, 'Review').getByText('Handoff A')).toBeVisible({ timeout: 10_000 })
  await expect(column(page, 'Backlog').getByText('Handoff B')).toBeVisible()
  expect(isActive((await sample()).implementer), 'board checked during the wind-down').toBe(true)

  await sampleUntil(
    'the implementer to exit',
    sample,
    (s) => !isActive(s.implementer),
    bQueued,
    45_000,
  )

  // Phase 2: the freed slot goes to A's review, not to B.
  const reviewing = await sampleUntil(
    'A to get its reviewer',
    sample,
    (s) =>
      (s.a.worker_session_id !== null && s.a.worker_session_id !== implementer) ||
      s.a.step === 'done',
    bQueued,
    30_000,
  )
  const reviewer = reviewing.a.worker_session_id ?? reviewing.a.last_worker_session_id
  expect(reviewer, 'reviewer recorded on A').toBeTruthy()
  expect(reviewer).not.toBe(implementer)

  // Phase 3: the reviewer moves A to Done and keeps running (terminal
  // closure). B still waits for that slot.
  await sampleUntil('A to reach Done', sample, (s) => s.a.step === 'done', bQueued, 30_000)
  type Phase3 = Sample & { reviewer: string }
  const withReviewer = async (): Promise<Phase3> => ({
    ...(await sample()),
    reviewer: await sessionStatus(request, auth, reviewer!),
  })
  const doneWhileReviewing = await withReviewer()
  expect(isActive(doneWhileReviewing.reviewer), 'reviewer still running after Done').toBe(true)
  bQueued(doneWhileReviewing)
  await sampleUntil(
    'the reviewer to exit',
    withReviewer,
    (s) => !isActive(s.reviewer),
    (s) => {
      if (isActive(s.reviewer)) bQueued(s)
    },
    45_000,
  )

  // Phase 4: with the slot free again, B starts.
  await expect
    .poll(async () => (await cardById(request, auth, projectId, b)).step, {
      timeout: 20_000,
      intervals: [250],
    })
    .not.toBe('backlog')
  await expect(column(page, 'Backlog').getByText('Handoff B')).toBeHidden({ timeout: 10_000 })
})

test('a worker that finishes straight to Done keeps its slot until it exits', async ({
  request,
  page,
}) => {
  test.setTimeout(90_000)
  const { token, auth } = await authenticate(request)
  const projectId = await createProject(request, auth, 'terminal', { review_enabled: false })
  const cardIds: string[] = []
  cleanup = () => quiesce(request, auth, projectId, cardIds)
  await setInstructions(request, auth, projectId, 'in_progress', closeThenHold('Implemented.'))

  const a = await createCard(request, auth, projectId, 'Terminal A')
  cardIds.push(a)
  const doneA = await sampleUntil(
    'A to reach Done',
    () => cardById(request, auth, projectId, a),
    (c) => c.step === 'done',
    () => {},
    30_000,
  )
  const implementer = doneA.last_worker_session_id
  expect(implementer, 'implementer recorded on A').toBeTruthy()

  const b = await createCard(request, auth, projectId, 'Terminal B')
  cardIds.push(b)

  type Sample = { b: CardRow; implementer: string }
  const sample = async (): Promise<Sample> => ({
    b: await cardById(request, auth, projectId, b),
    implementer: await sessionStatus(request, auth, implementer!),
  })
  const bQueuedWhileRunning = (s: Sample) => {
    if (!isActive(s.implementer)) return
    expect(s.b.step, `B must stay queued: ${JSON.stringify(s)}`).toBe('backlog')
    expect(s.b.worker_session_id, `B must have no worker: ${JSON.stringify(s)}`).toBeNull()
  }
  const first = await sample()
  expect(isActive(first.implementer), 'B was created while the implementer still ran').toBe(true)
  bQueuedWhileRunning(first)

  await loadAt(page, token, `/projects/${projectId}`)
  await expect(column(page, 'Backlog').getByText('Terminal B')).toBeVisible({ timeout: 10_000 })
  expect(isActive((await sample()).implementer), 'board checked during the wind-down').toBe(true)

  await sampleUntil(
    'the implementer to exit',
    sample,
    (s) => !isActive(s.implementer),
    bQueuedWhileRunning,
    45_000,
  )

  await expect
    .poll(async () => (await cardById(request, auth, projectId, b)).step, {
      timeout: 20_000,
      intervals: [250],
    })
    .not.toBe('backlog')
  await expect(column(page, 'Backlog').getByText('Terminal B')).toBeHidden({ timeout: 10_000 })
})

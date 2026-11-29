/**
 * Call by name: does an utterance open by addressing one of the assistants?
 *
 * "Hey Nova, how's the build" → Nova, "how's the build". The name must be
 * the first thing said (after an optional greeting): a name in the middle of
 * a sentence is talk about an assistant, not to it.
 *
 * Matching is on a speech transcript (typed text follows the same rules),
 * so it ignores case and accents. A name that is also an ordinary word
 * ("Will", "May", "Scout": `ORDINARY_WORDS`) needs something to tell a call
 * from a sentence that happens to open with it ("Will you check the
 * build?"):
 *  - a greeting before the name ("hey Will you there"), or
 *  - a pause after it — a comma or other punctuation ("Will, check the
 *    build") — or nothing after it at all ("Will").
 * Any other name ("Nova deploy it") is a call as soon as it opens the
 * utterance: recognisers rarely write the comma.
 *
 * Exact names are looked for first, over every assistant. Only when none
 * matches, and only after a greeting, a single-word name of five or more
 * letters may be one letter off — which is how recognisers usually get an
 * unfamiliar name wrong — and then only when exactly one name is that close.
 *
 * "Everyone, …" (room mode): `addressedEveryone`.
 */

export interface AddressedAssistant {
  id: string
  /** What was said after the name; empty when only the name was said. */
  rest: string
}

/** Words that may come before a name: "hey Nova". */
export const GREETING_WORDS = ['hey', 'hi', 'hello', 'ok', 'okay', 'yo'] as const

/** What addresses every assistant in room mode: "everyone, …". */
export const ROOM_WORDS = ['everyone', 'everybody', 'all of you', 'team'] as const

/**
 * Names no assistant may have: the matcher reads them as a greeting or as a
 * call to everyone. The ONE list — this matcher and the add / edit dialog
 * (`AssistantDialog`) both read it, and the server refuses the same words
 * (`db::crud::assistants::validate_name`).
 */
export const RESERVED_ASSISTANT_NAMES: readonly string[] = [...GREETING_WORDS, ...ROOM_WORDS]

/** A name as the server compares it: lower-case, no accents, and without
 *  spaces, `-` and `'`. Two names that fold to the same string are the same
 *  name when spoken. */
export function foldAssistantName(name: string): string {
  return name
    .normalize('NFD')
    .replace(/\p{M}/gu, '')
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]/gu, '')
}

const RESERVED_FOLDED = new Set(RESERVED_ASSISTANT_NAMES.map(foldAssistantName))

/** True when `name` is one of `RESERVED_ASSISTANT_NAMES`, or opens with
 *  one: "Hey Nova" is heard as a greeting plus "Nova", "Team Lead" as the
 *  room word. The server applies the same rule. */
export function isReservedAssistantName(name: string): boolean {
  const first = name.trim().split(/\s+/)[0] ?? ''
  return (
    RESERVED_FOLDED.has(foldAssistantName(name)) || RESERVED_FOLDED.has(foldAssistantName(first))
  )
}

/**
 * Names that are also everyday words, so a sentence may simply open with
 * them. An assistant with one of these names answers to a greeting or a
 * pause ("hey Will", "Will, …"), not to the bare word.
 */
const ORDINARY_WORDS = new Set(
  (
    'will may mark max bill art grace hope joy rose pat sue rob jack don bob drew faith ' +
    'april june august summer dawn chase hunter penny ray frank miles rich sky sage ace ash ' +
    'dev ops brief scout planner coder guide chief boss buddy friend helper agent bot'
  ).split(' '),
)

const GREETINGS = new Set<string>(GREETING_WORDS)

/** Letters and digits of a word, lower-cased, without accents. */
const bare = foldAssistantName

/** True when `a` and `b` differ by at most one inserted, removed or changed
 *  letter. */
function withinOneEdit(a: string, b: string): boolean {
  if (a === b) return true
  if (Math.abs(a.length - b.length) > 1) return false
  const [short, long] = a.length <= b.length ? [a, b] : [b, a]
  let i = 0
  while (i < short.length && short[i] === long[i]) i++
  if (short.length === long.length) return short.slice(i + 1) === long.slice(i + 1)
  return short.slice(i) === long.slice(i + 1)
}

const PAUSE = ',.:;!?…—–-'

interface Opening {
  words: string[]
  /** The utterance opens with a greeting word and says more after it. */
  greeted: boolean
  /** Index of the first word after the greeting. */
  start: number
}

function opening(text: string): Opening {
  const words = text.trim().split(/\s+/).filter(Boolean)
  const greeted = words.length > 1 && GREETINGS.has(bare(words[0]))
  return { words, greeted, start: greeted ? 1 : 0 }
}

/** The `count` words from `o.start` are a call rather than the start of a
 *  sentence: greeted, or nothing follows, or a pause follows — or, when
 *  `bareOk`, whatever follows. */
function isCall(o: Opening, count: number, bareOk: boolean): boolean {
  if (o.greeted) return true
  const end = o.start + count
  if (end >= o.words.length) return true
  const last = o.words[end - 1]
  if (PAUSE.includes(last[last.length - 1]) || PAUSE.includes(o.words[end][0])) return true
  return bareOk
}

/** `nameWords` (bare) are said, exactly, at the opening. */
function saidExactly(o: Opening, nameWords: string[]): boolean {
  if (nameWords.length === 0 || o.start + nameWords.length > o.words.length) return false
  return nameWords.every((w, i) => bare(o.words[o.start + i]) === w)
}

function restAfter(o: Opening, count: number): string {
  return o.words
    .slice(o.start + count)
    .join(' ')
    .replace(/^[\s,.:;!?…—–-]+/, '')
}

function wordsOf(name: string): string[] {
  return name.trim().split(/\s+/).map(bare).filter(Boolean)
}

export function addressedAssistant(
  text: string,
  assistants: { id: string; name: string }[],
): AddressedAssistant | null {
  const o = opening(text)
  if (o.words.length === 0) return null

  // Exact names first, over every assistant; the longest first, so
  // "Nova Prime" wins over "Nova".
  const byLength = [...assistants].sort((a, b) => b.name.length - a.name.length)
  for (const a of byLength) {
    const nameWords = wordsOf(a.name)
    const bareOk = !(nameWords.length === 1 && ORDINARY_WORDS.has(nameWords[0]))
    if (!saidExactly(o, nameWords) || !isCall(o, nameWords.length, bareOk)) continue
    return { id: a.id, rest: restAfter(o, nameWords.length) }
  }

  // Then one letter off — after a greeting only, and only when one single
  // name is that close: "hey Novac" with Novak and Nowak is nobody's call.
  if (!o.greeted) return null
  const said = bare(o.words[o.start])
  const close = assistants.filter((a) => {
    const nameWords = wordsOf(a.name)
    return nameWords.length === 1 && nameWords[0].length >= 5 && withinOneEdit(said, nameWords[0])
  })
  if (close.length !== 1) return null
  return { id: close[0].id, rest: restAfter(o, 1) }
}

const ROOM_PHRASES = [...ROOM_WORDS].sort((a, b) => b.length - a.length).map(wordsOf)

/** After "everyone" these make a statement about people, not a call:
 *  "everyone is late", "everybody knows that". */
const STATEMENT_WORDS = new Set(
  'is was are were has had will would can could should knows thinks wants needs likes loves hates says said else in at on here there'.split(
    ' ',
  ),
)

/**
 * An utterance addressed to all assistants: "Everyone, status?", "everyone
 * what's your status", "hey team status". `rest` is what was said after it.
 * Not a call: a statement about people ("Everyone is late today", "All of
 * you are late"), and a bare "team", which mostly opens a sentence ("Team
 * meeting moved to 5") — that one needs a greeting or a pause.
 */
export function addressedEveryone(text: string): { rest: string } | null {
  const o = opening(text)
  for (const phrase of ROOM_PHRASES) {
    if (!saidExactly(o, phrase)) continue
    const next = bare(o.words[o.start + phrase.length] ?? '')
    const bareOk = phrase[0] !== 'team' && !STATEMENT_WORDS.has(next)
    if (isCall(o, phrase.length, bareOk)) return { rest: restAfter(o, phrase.length) }
  }
  return null
}

import { test, expect } from '../harness'
import {
  addressedAssistant,
  addressedEveryone,
  foldAssistantName,
  isReservedAssistantName,
  RESERVED_ASSISTANT_NAMES,
} from '../../src/voice/assistantName'

/**
 * Call by name (`web/src/voice/assistantName.ts`), tested as plain
 * functions: no page, no server traffic. The web app has no unit-test
 * runner of its own, so these run with the e2e suite.
 *
 *  - an exact name wins over one that is a letter off ("Nova" / "Novak");
 *  - a fuzzy match needs a greeting and exactly one name that close;
 *  - without a greeting, a name that is also an everyday word is a call
 *    only before a pause or when it is all that was said ("Will you check
 *    the build?" is not); any other name is a call as it stands;
 *  - "everyone" is a call unless it opens a statement; "team" needs a
 *    greeting or a pause;
 *  - the reserved names are the greeting and room words, compared folded.
 */

const ROSTER = [
  { id: 'nova', name: 'Nova' },
  { id: 'novak', name: 'Novak' },
  { id: 'will', name: 'Will' },
  { id: 'prime', name: 'Nova Prime' },
  { id: 'zoe', name: 'Zoë' },
]

const call = (text: string, roster = ROSTER) => addressedAssistant(text, roster)

test('an exact name is found before a name one letter off', () => {
  expect(call('hey Nova')).toEqual({ id: 'nova', rest: '' })
  expect(call('hey Novak, status')).toEqual({ id: 'novak', rest: 'status' })
  // Order in the roster does not matter.
  expect(call('hey Nova', [...ROSTER].reverse())).toEqual({ id: 'nova', rest: '' })
  // The longest exact name wins: "Nova Prime" over "Nova".
  expect(call('Hey Nova Prime, go')).toEqual({ id: 'prime', rest: 'go' })
  // Case and accents are ignored.
  expect(call('hey ZOE what time is it')).toEqual({ id: 'zoe', rest: 'what time is it' })
})

test('a name one letter off counts only after a greeting and when one name is that close', () => {
  // "Novac" is one letter from Novak; Nova is too short to be guessed at.
  expect(call('hey Novac how is the build')).toEqual({ id: 'novak', rest: 'how is the build' })
  // No greeting: no guessing, even before a comma.
  expect(call('Novac, how is the build')).toBeNull()
  // Two names are each one letter from what was heard: nobody's call.
  const twins = [
    { id: 'sanna', name: 'Sanna' },
    { id: 'hanna', name: 'Hanna' },
  ]
  expect(call('hey Manna are you there', twins)).toBeNull()
  expect(call('hey Hanna are you there', twins)).toEqual({ id: 'hanna', rest: 'are you there' })
})

test('without a greeting, an everyday-word name is a call only before a pause or on its own', () => {
  expect(call('Nova, deploy it')).toEqual({ id: 'nova', rest: 'deploy it' })
  expect(call('Nova')).toEqual({ id: 'nova', rest: '' })
  expect(call('Nova?')).toEqual({ id: 'nova', rest: '' })
  expect(call('Will: check the build')).toEqual({ id: 'will', rest: 'check the build' })
  // An ordinary sentence that opens with a name that is an everyday word.
  expect(call('Will you check the build?')).toBeNull()
  // Recognisers rarely write the comma: an unusual name needs none.
  expect(call('Nova deploy it')).toEqual({ id: 'nova', rest: 'deploy it' })
  // A name in the middle of a sentence is talk about an assistant.
  expect(call('tell Nova to deploy it')).toBeNull()
  expect(call('')).toBeNull()
})

test('after a greeting the name needs no pause', () => {
  expect(call('hey Will you there')).toEqual({ id: 'will', rest: 'you there' })
  expect(call('Hey Nova, is the build green')).toEqual({ id: 'nova', rest: 'is the build green' })
  expect(call('ok Nova stop')).toEqual({ id: 'nova', rest: 'stop' })
})

test('“everyone” is a call unless it opens a statement; “team” needs a greeting or a pause', () => {
  expect(addressedEveryone('Everyone, status?')).toEqual({ rest: 'status?' })
  expect(addressedEveryone('hey team status')).toEqual({ rest: 'status' })
  expect(addressedEveryone('All of you, report')).toEqual({ rest: 'report' })
  expect(addressedEveryone('Everyone')).toEqual({ rest: '' })
  expect(addressedEveryone('everyone what is your status')).toEqual({ rest: 'what is your status' })
  expect(addressedEveryone('Team, status')).toEqual({ rest: 'status' })
  expect(addressedEveryone('Everyone is late today')).toBeNull()
  expect(addressedEveryone('Team meeting moved to 5')).toBeNull()
  expect(addressedEveryone('All of you are late')).toBeNull()
})

test('reserved names are the greeting and room words, compared the way the server folds names', () => {
  expect(RESERVED_ASSISTANT_NAMES).toEqual([
    'hey',
    'hi',
    'hello',
    'ok',
    'okay',
    'yo',
    'everyone',
    'everybody',
    'all of you',
    'team',
  ])
  expect(isReservedAssistantName('Team')).toBe(true)
  expect(isReservedAssistantName('HEY')).toBe(true)
  expect(isReservedAssistantName('All-of you')).toBe(true)
  expect(isReservedAssistantName('Nova')).toBe(false)
  // A name that opens with a reserved word is heard as that word.
  expect(isReservedAssistantName('Team Lead')).toBe(true)
  expect(isReservedAssistantName('Hey Nova')).toBe(true)
  expect(foldAssistantName("Zoë-Ann O'Neil")).toBe('zoeannoneil')
  expect(foldAssistantName('No-va')).toBe(foldAssistantName('Nova'))
})

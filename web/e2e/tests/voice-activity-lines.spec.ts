import { test, expect } from '../harness'
import { activityLine, speakable } from '../../src/voice/activity'

/**
 * The voice assistant's spoken activity lines are built from a tool call's
 * name and input, and only when there is something specific to say. These
 * exercise the pure helper in `src/voice/activity.ts` directly (node-side,
 * no page); the store's timing is covered in voice-thinking.spec.ts.
 */

const sessions: Record<string, string> = { 'sess-1': 'Infra' }
const name = (id: string) => sessions[id]

test('specific lines from the tool input', () => {
  expect(
    activityLine('mcp__peckboard__search_web', { query: 'weather in Berlin tomorrow' }),
  ).toEqual({ kind: 'web', text: 'Searching for weather in Berlin tomorrow.' })
  expect(activityLine('WebSearch', { query: 'Berlin forecast' })?.kind).toBe('web')
  expect(activityLine('fetch_url', { url: 'https://www.bbc.co.uk/news/x?y=1' })?.text).toBe(
    'Reading bbc.co.uk.',
  )
  expect(activityLine('homekit_set', { device: 'Desk lamp', value: 60 })?.text).toBe(
    'Adjusting Desk lamp.',
  )
  expect(activityLine('homekit_list', {})?.text).toBe('Checking the house.')
  expect(activityLine('read_file', { path: 'notes/todo.md' })?.text).toBe('Reading todo.md.')
  expect(activityLine('send_message', { session_id: 'sess-1', text: 'hi' }, name)?.text).toBe(
    'Messaging Infra.',
  )
  expect(activityLine('read_session', { session_id: 'sess-1' }, name)?.text).toBe(
    'Reading the Infra session.',
  )
  expect(activityLine('printer_status', {})?.text).toBe('Checking the printers.')
  expect(activityLine('ssh_run', { host: 'web1', command: 'uptime' })?.text).toBe(
    'Running that on web1.',
  )
})

test('silent when there is nothing specific to say', () => {
  expect(activityLine('mystery_tool', { query: 'anything' })).toBeNull()
  expect(activityLine('run_command', { command: 'ls' })).toBeNull()
  expect(activityLine('search_web', {})).toBeNull()
  // An unknown session id is never read out.
  expect(activityLine('send_message', { session_id: 'abc123def456' }, name)).toBeNull()
  // Code, paths, urls and ids are not spoken.
  expect(activityLine('search_files', { query: 'fn\\s+main\\(' })).toBeNull()
  expect(activityLine('fetch_url', { url: 'not a url' })).toBeNull()
  expect(activityLine('fetch_url', { url: 'http://192.168.1.4/x' })).toBeNull()
  expect(activityLine('homekit_set', { device: '7f3a9c2e1b4d' })).toBeNull()
  expect(activityLine('read_file', { path: '/tmp/a/<weird>.md' })).toBeNull()
})

test('long input is cut to a few words', () => {
  expect(speakable('one two three four five six seven eight nine ten')).toBe(
    'one two three four five six seven eight',
  )
  expect(speakable('what is the weather?')).toBe('what is the weather')
  expect(speakable('snake_case_name')).toBeNull()
  expect(speakable('see https://example.com')).toBeNull()
})

/**
 * Spoken activity updates during a long voice turn: one short line about
 * what the assistant is doing, built from a tool call's name and input
 * ("Searching for weather in Berlin.", "Reading bbc.co.uk.").
 *
 * Only specific lines: a tool with nothing concrete to say (an unknown
 * tool, or input that is an id, code, or a path) gives `null`, and the
 * store stays silent. Each line carries a `kind`, so a turn that reads ten
 * files mentions it once. The store decides when (and whether) to play it.
 */

export interface ActivityLine {
  /** One per kind of work per turn ("web", "files", …). */
  kind: string
  /** Plain words, sent to Kokoro and to the echo filter. */
  text: string
}

/** Longest bit of tool input repeated aloud. */
const MAX_WORDS = 8
const MAX_CHARS = 60

/** `mcp__peckboard__search_web` → `search_web`; lowercased. */
export function bareToolName(name: string): string {
  const parts = name.split('__')
  return (parts[parts.length - 1] ?? name).toLowerCase()
}

/** A short, speakable phrase from user-ish text, or `null` when it looks
 *  like code, an id, a path, or a URL. Cut to `MAX_WORDS` words. */
export function speakable(value: unknown): string | null {
  if (typeof value !== 'string') return null
  const text = value.replace(/\s+/g, ' ').trim()
  if (!text) return null
  // Code, markup, paths, urls, regexes.
  if (/[{}<>[\]\\/|=`$^*;#@~]|:\/\//.test(text)) return null
  if (/^[\d\s.,:-]+$/.test(text)) return null
  const words = text.split(' ')
  // Ids: a long token of hex / mixed letters and digits, or snake_case.
  if (words.some((w) => /_/.test(w) || (/\d/.test(w) && /[a-z]/i.test(w) && w.length >= 8))) {
    return null
  }
  let out = words.slice(0, MAX_WORDS).join(' ')
  if (out.length > MAX_CHARS) out = out.slice(0, MAX_CHARS).replace(/\s+\S*$/, '')
  out = out.replace(/[.,;:!?-]+$/, '')
  return out || null
}

/** `https://www.bbc.co.uk/news/x` → `bbc.co.uk`. */
export function speakableHost(value: unknown): string | null {
  if (typeof value !== 'string') return null
  try {
    const host = new URL(value.trim()).hostname.replace(/^www\./, '')
    if (!host || /^[\d.]+$/.test(host) || host.includes(':')) return null
    return host
  } catch {
    return null
  }
}

/** `notes/todo.md` → `todo.md`; `null` for anything not file-like. */
function speakableFile(value: unknown): string | null {
  if (typeof value !== 'string') return null
  const base = value.trim().split(/[\\/]/).pop() ?? ''
  if (!base || base.length > 40 || !/^[\w .()-]+$/.test(base)) return null
  return base
}

function str(input: Record<string, unknown>, ...keys: string[]): unknown {
  for (const k of keys) if (input[k] !== undefined) return input[k]
  return undefined
}

/** A session's display name by id, for "Asking Infra." */
export type SessionName = (id: string) => string | null | undefined

/**
 * The line for one tool call, or `null` when there is nothing specific to
 * say. `sessionName` resolves a session id to the name the user knows.
 */
export function activityLine(
  name: string,
  rawInput: unknown,
  sessionName: SessionName = () => null,
): ActivityLine | null {
  const tool = bareToolName(name)
  const input =
    rawInput && typeof rawInput === 'object' && !Array.isArray(rawInput)
      ? (rawInput as Record<string, unknown>)
      : {}
  const line = (kind: string, text: string): ActivityLine => ({ kind, text })

  switch (tool) {
    case 'search_web':
    case 'websearch':
    case 'web_search': {
      const q = speakable(str(input, 'query', 'q'))
      return q ? line('web', `Searching for ${q}.`) : null
    }
    case 'fetch_url':
    case 'fetch_web':
    case 'parse_web':
    case 'webfetch':
    case 'web_get_part': {
      const host = speakableHost(str(input, 'url'))
      return host ? line('web-page', `Reading ${host}.`) : null
    }
    case 'browser_open': {
      const host = speakableHost(str(input, 'url'))
      return host ? line('browser', `Opening ${host}.`) : null
    }
    case 'homekit_list':
      return line('home', 'Checking the house.')
    case 'homekit_get': {
      const device = speakable(str(input, 'device'))
      return line('home', device ? `Checking ${device}.` : 'Checking the house.')
    }
    case 'homekit_set': {
      const device = speakable(str(input, 'device'))
      return device ? line('home-set', `Adjusting ${device}.`) : null
    }
    case 'printer_list':
    case 'printer_status':
    case 'print_list': {
      const printer = speakable(str(input, 'printer'))
      return line('printers', printer ? `Checking ${printer}.` : 'Checking the printers.')
    }
    case 'read_file':
    case 'read': {
      const file = speakableFile(str(input, 'path', 'file_path'))
      return file ? line('files', `Reading ${file}.`) : null
    }
    case 'search_files':
    case 'grep': {
      const q = speakable(str(input, 'query', 'pattern'))
      return q ? line('files-search', `Searching the files for ${q}.`) : null
    }
    case 'memory_list':
    case 'memory_read':
    case 'team_memory_list':
    case 'team_memory_get':
      return line('memory', 'Checking my notes.')
    case 'assistant_memory':
      return input.action === 'list' ? line('memory', 'Checking my notes.') : null
    case 'read_session':
    case 'read_worker_session': {
      const who = speakable(sessionName(String(str(input, 'session_id') ?? '')))
      return who ? line('session-read', `Reading the ${who} session.`) : null
    }
    case 'send_message': {
      const who = speakable(sessionName(String(str(input, 'session_id') ?? '')))
      return who ? line('session-send', `Messaging ${who}.`) : null
    }
    case 'find_session':
    case 'search_sessions': {
      const q = speakable(str(input, 'query'))
      return q ? line('session-find', `Looking for ${q}.`) : null
    }
    case 'list_cards':
    case 'list_projects':
      return line('board', 'Checking the board.')
    case 'ssh_run': {
      const host = speakable(str(input, 'host'))
      return host ? line('ssh', `Running that on ${host}.`) : null
    }
    default:
      return null
  }
}

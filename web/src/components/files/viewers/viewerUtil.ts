/**
 * Pure helpers of the folder file browser's viewers (card 5): CSV parsing,
 * hex rows, line splitting, Markdown link resolution and language names.
 * Kept free of React so `file-browser-viewers.spec.ts` can test them
 * directly.
 */
import { extOf, parentPath } from '../../../lib/filesUtil'

/** Text window size used by the full viewers (the API maximum, 1 MiB). */
export const TEXT_WINDOW = 1024 * 1024
/** Text read by the light previews in the side pane. */
export const PREVIEW_WINDOW = 4 * 1024
/** Bytes per hex page. */
export const HEX_PAGE = 4 * 1024
/** Hex bytes the full viewer keeps on screen at most (Load More stops there). */
export const HEX_MAX = 256 * 1024
/** Largest file the code viewer highlights; larger code opens as plain text. */
export const CODE_MAX = 1024 * 1024
/** Largest PDF fetched for rendering. */
export const PDF_MAX = 64 * 1024 * 1024
/** CSV records shown. */
export const CSV_MAX_RECORDS = 200

// ── CSV ──────────────────────────────────────────────────────────────────

export interface CsvResult {
  records: string[][]
  /** More records follow the ones returned (either in the text or the file). */
  cut: boolean
}

/**
 * Parse CSV / TSV text with quoted fields (`"a ""b"""`), delimiters and
 * line breaks inside quotes, and CRLF or LF records. `complete` says whether
 * `text` is the whole file; when it is not, the last (possibly partial)
 * record is dropped.
 */
export function parseCsv(
  text: string,
  opts: { delimiter?: string; maxRecords?: number; complete?: boolean } = {},
): CsvResult {
  const delim = opts.delimiter ?? ','
  const max = opts.maxRecords ?? CSV_MAX_RECORDS
  const complete = opts.complete ?? true
  const records: string[][] = []
  let row: string[] = []
  let field = ''
  let quoted = false
  let i = 0
  const n = text.length
  // Skip a UTF-8 byte order mark.
  if (text.charCodeAt(0) === 0xfeff) i = 1
  let rowStarted = false
  const endRow = () => {
    row.push(field)
    records.push(row)
    row = []
    field = ''
    rowStarted = false
  }
  while (i < n) {
    const c = text[i]
    if (quoted) {
      if (c === '"') {
        if (text[i + 1] === '"') {
          field += '"'
          i += 2
          continue
        }
        quoted = false
        i += 1
        continue
      }
      field += c
      i += 1
      continue
    }
    if (c === '"' && field === '') {
      quoted = true
      rowStarted = true
      i += 1
      continue
    }
    if (c === delim) {
      row.push(field)
      field = ''
      rowStarted = true
      i += 1
      continue
    }
    if (c === '\r' || c === '\n') {
      endRow()
      i += c === '\r' && text[i + 1] === '\n' ? 2 : 1
      if (records.length > max) break
      continue
    }
    field += c
    rowStarted = true
    i += 1
  }
  let cut = false
  if (records.length > max) {
    cut = true
  } else if (i >= n && (rowStarted || field !== '' || row.length > 0)) {
    // Text ended inside a record.
    if (complete) endRow()
    else cut = true
  } else if (!complete) {
    cut = true
  }
  return { records: records.slice(0, max), cut: cut || records.length > max }
}

export function csvDelimiter(name: string): string {
  return extOf(name) === 'tsv' ? '\t' : ','
}

// ── Hex ──────────────────────────────────────────────────────────────────

export interface HexRow {
  offset: number
  /** 16 two-digit cells (`null` past the end of the data). */
  cells: (string | null)[]
  /** Raw byte values, for styling zero bytes. */
  bytes: number[]
  ascii: string
}

export function hexRows(bytes: Uint8Array, baseOffset = 0): HexRow[] {
  const rows: HexRow[] = []
  for (let at = 0; at < bytes.length; at += 16) {
    const cells: (string | null)[] = []
    const raw: number[] = []
    let ascii = ''
    for (let k = 0; k < 16; k++) {
      const idx = at + k
      if (idx >= bytes.length) {
        cells.push(null)
        continue
      }
      const b = bytes[idx]
      raw.push(b)
      cells.push(b.toString(16).padStart(2, '0'))
      ascii += b >= 0x20 && b < 0x7f ? String.fromCharCode(b) : '.'
    }
    rows.push({ offset: baseOffset + at, cells, bytes: raw, ascii })
  }
  return rows
}

export function hexOffset(n: number): string {
  return n.toString(16).padStart(8, '0')
}

// ── Text ─────────────────────────────────────────────────────────────────

/**
 * Split joined text windows into lines. While more of the file follows
 * (`complete` false) the last, unterminated piece is held back so a line is
 * never shown cut in half; it is returned as `rest` for the next join.
 */
export function splitLines(text: string, complete: boolean): { lines: string[]; rest: string } {
  const parts = text.split('\n')
  for (let k = 0; k < parts.length; k++) {
    if (parts[k].endsWith('\r')) parts[k] = parts[k].slice(0, -1)
  }
  if (complete) {
    // A trailing newline does not open an extra, empty line.
    if (parts.length > 1 && parts[parts.length - 1] === '') parts.pop()
    return { lines: parts, rest: '' }
  }
  const rest = parts.pop() ?? ''
  return { lines: parts, rest }
}

// ── Markdown links ───────────────────────────────────────────────────────

/** `true` for an absolute URL (`https:`, `data:`, protocol-relative `//`). */
export function isAbsoluteUrl(src: string): boolean {
  return /^[a-z][a-z0-9+.-]*:/i.test(src) || src.startsWith('//')
}

/**
 * Resolve a relative link of the Markdown file at `filePath` to a
 * tree-relative path, or `null` when it is absolute, empty, points above the
 * tree root, or names a reserved `.git` component. Query and fragment are
 * dropped; percent-escapes are decoded.
 */
export function resolveRelative(filePath: string, src: string): string | null {
  if (!src || isAbsoluteUrl(src)) return null
  let s = src.split('#')[0].split('?')[0]
  try {
    s = decodeURIComponent(s)
  } catch {
    return null
  }
  if (!s) return null
  const parts = s.startsWith('/') ? [] : parentPath(filePath).split('/').filter(Boolean)
  for (const seg of s.split('/')) {
    if (seg === '' || seg === '.') continue
    if (seg === '..') {
      if (!parts.length) return null
      parts.pop()
      continue
    }
    if (seg.toLowerCase() === '.git') return null
    parts.push(seg)
  }
  return parts.length ? parts.join('/') : null
}

// ── Languages ────────────────────────────────────────────────────────────

const LANGS: Record<string, [string, string]> = {
  rs: ['rust', 'Rust'],
  ts: ['typescript', 'TypeScript'],
  tsx: ['typescript', 'TypeScript JSX'],
  js: ['javascript', 'JavaScript'],
  jsx: ['javascript', 'JavaScript JSX'],
  mjs: ['javascript', 'JavaScript'],
  cjs: ['javascript', 'JavaScript'],
  py: ['python', 'Python'],
  go: ['go', 'Go'],
  java: ['java', 'Java'],
  kt: ['kotlin', 'Kotlin'],
  kts: ['kotlin', 'Kotlin'],
  c: ['c', 'C'],
  h: ['c', 'C header'],
  cc: ['cpp', 'C++'],
  cpp: ['cpp', 'C++'],
  cxx: ['cpp', 'C++'],
  hpp: ['cpp', 'C++ header'],
  cs: ['csharp', 'C#'],
  rb: ['ruby', 'Ruby'],
  php: ['php', 'PHP'],
  sh: ['bash', 'Shell'],
  bash: ['bash', 'Shell'],
  zsh: ['bash', 'Shell'],
  ps1: ['powershell', 'PowerShell'],
  toml: ['ini', 'TOML'],
  ini: ['ini', 'INI'],
  cfg: ['ini', 'Config'],
  conf: ['ini', 'Config'],
  yaml: ['yaml', 'YAML'],
  yml: ['yaml', 'YAML'],
  json: ['json', 'JSON'],
  jsonl: ['json', 'JSON Lines'],
  html: ['xml', 'HTML'],
  htm: ['xml', 'HTML'],
  xml: ['xml', 'XML'],
  svg: ['xml', 'SVG'],
  vue: ['xml', 'Vue'],
  svelte: ['xml', 'Svelte'],
  css: ['css', 'CSS'],
  scss: ['scss', 'SCSS'],
  less: ['less', 'Less'],
  sql: ['sql', 'SQL'],
  swift: ['swift', 'Swift'],
  lua: ['lua', 'Lua'],
  pl: ['perl', 'Perl'],
  r: ['r', 'R'],
  scala: ['scala', 'Scala'],
  gradle: ['gradle', 'Gradle'],
  graphql: ['graphql', 'GraphQL'],
  dart: ['dart', 'Dart'],
  ex: ['elixir', 'Elixir'],
  exs: ['elixir', 'Elixir'],
  erl: ['erlang', 'Erlang'],
  hs: ['haskell', 'Haskell'],
  ml: ['ocaml', 'OCaml'],
  clj: ['clojure', 'Clojure'],
  mk: ['makefile', 'Makefile'],
  cmake: ['cmake', 'CMake'],
  dockerfile: ['dockerfile', 'Dockerfile'],
  patch: ['diff', 'Patch'],
  diff: ['diff', 'Diff'],
  md: ['markdown', 'Markdown'],
  markdown: ['markdown', 'Markdown'],
  log: ['', 'Log'],
}

const NAMED: Record<string, [string, string]> = {
  makefile: ['makefile', 'Makefile'],
  dockerfile: ['dockerfile', 'Dockerfile'],
  'cmakelists.txt': ['cmake', 'CMake'],
}

/** highlight.js language id (`''` = none) and display name for a file. */
export function languageOf(name: string): { id: string; label: string } {
  const lower = name.toLowerCase()
  const hit = NAMED[lower] ?? LANGS[extOf(name)]
  if (hit) return { id: hit[0], label: hit[1] }
  return { id: '', label: 'Plain text' }
}

/** Extensions whose content is shown as source and never rendered. */
export function isSourceOnly(name: string): boolean {
  const e = extOf(name)
  return e === 'svg' || e === 'html' || e === 'htm'
}

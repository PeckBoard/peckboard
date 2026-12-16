/**
 * Wake phrases: what wakes an assistant at a network speaker ("Hey Nova").
 * The server is the authority (2–60 characters, unique across assistants
 * ignoring case and punctuation); these helpers mirror it so the dialog can
 * say so before saving, and add soft warnings the server does not enforce.
 */

export const WAKE_PHRASE_MIN = 2
export const WAKE_PHRASE_MAX = 60

/** A phrase as compared, as the server does it
 *  (`db::crud::assistants::normalize_wake_phrase`): lower-case words,
 *  apostrophes joining a word, any other punctuation splitting words, one
 *  space between words ("Nova-Bot" and "nova bot" are the same). */
export function normalizeWakePhrase(raw: string): string {
  return raw
    .toLowerCase()
    .replace(/['’]/g, '')
    .split(/[^\p{L}\p{N}]+/u)
    .filter(Boolean)
    .join(' ')
}

/** Insert / delete / substitute distance between two strings. */
export function editDistance(a: string, b: string): number {
  if (a === b) return 0
  let prev = Array.from({ length: b.length + 1 }, (_, j) => j)
  for (let i = 1; i <= a.length; i++) {
    const row = [i]
    for (let j = 1; j <= b.length; j++) {
      row[j] = Math.min(prev[j] + 1, row[j - 1] + 1, prev[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1))
    }
    prev = row
  }
  return prev[b.length]
}

export interface WakePhraseCheck {
  /** Blocks saving: the server would refuse it. */
  error: string
  /** Shown, but saving is allowed. */
  warning: string
}

/**
 * Check a wake phrase against the other assistants' phrases. Empty is
 * allowed (speakers then never wake this assistant).
 *
 * Similar-sounding phrases are judged on the whole phrase: a shared first
 * word alone is not a warning, since most phrases open with "Hey".
 */
export function checkWakePhrase(
  raw: string,
  others: { name: string; wake_phrase?: string | null }[],
): WakePhraseCheck {
  const phrase = raw.trim()
  if (!phrase) return { error: '', warning: '' }
  if (phrase.length < WAKE_PHRASE_MIN || phrase.length > WAKE_PHRASE_MAX)
    return {
      error: `Use ${WAKE_PHRASE_MIN} to ${WAKE_PHRASE_MAX} characters`,
      warning: '',
    }
  const norm = normalizeWakePhrase(phrase)
  if (norm.length < WAKE_PHRASE_MIN)
    return { error: 'Use at least two letters or digits', warning: '' }
  const withPhrase = others
    .map((a) => ({ name: a.name, norm: normalizeWakePhrase(a.wake_phrase ?? '') }))
    .filter((a) => a.norm)
  const twin = withPhrase.find((a) => a.norm === norm)
  if (twin) return { error: `${twin.name} already wakes to this phrase`, warning: '' }

  const words = norm.split(' ')
  if (words.length < 2 || norm.replace(/ /g, '').length < 6)
    return {
      error: '',
      warning: 'A short phrase may trigger by accident. Use two words or more, like “Hey Nova”.',
    }
  const near = withPhrase.find((a) => {
    const dist = editDistance(norm, a.norm)
    return dist <= 2 || dist / Math.max(norm.length, a.norm.length) <= 0.25
  })
  if (near)
    return {
      error: '',
      warning: `Sounds close to ${near.name}’s phrase. The speaker may wake the wrong assistant.`,
    }
  return { error: '', warning: '' }
}

//! Wake-phrase matching on a phrase transcript: the transcript must START
//! with an assistant's wake phrase (case- and punctuation-insensitive);
//! whatever follows is the request.

use crate::db::models::Assistant;

/// Apostrophes join a word ("what's" → "whats"); other punctuation splits.
fn is_joiner(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}')
}

/// Lowercase words of `s`, punctuation stripped, spaces collapsed: the same
/// rule the uniqueness check uses (`normalize_wake_phrase`).
pub(crate) fn normalize(s: &str) -> String {
    crate::db::crud::assistants::normalize_wake_phrase(s)
}

fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() {
            cur.extend(c.to_lowercase());
        } else if is_joiner(c) {
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `s` after its first `n` words, leading punctuation and spaces trimmed,
/// original casing kept.
fn after_words(s: &str, n: usize) -> &str {
    let mut seen = 0;
    let mut in_word = false;
    for (i, c) in s.char_indices() {
        let word_char = c.is_alphanumeric() || (in_word && is_joiner(c));
        if word_char && !in_word {
            if seen == n {
                return trim_lead(&s[i..]);
            }
            in_word = true;
        } else if !word_char && in_word {
            in_word = false;
            seen += 1;
        }
    }
    ""
}

fn trim_lead(s: &str) -> &str {
    s.trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim_end()
}

/// The assistant whose wake phrase starts `transcript` (the longest one
/// when several do) and the request after it (empty when only the phrase
/// was said). Assistants without a wake phrase never match.
pub(crate) fn match_wake<'a>(
    transcript: &str,
    assistants: &'a [Assistant],
) -> Option<(&'a Assistant, String)> {
    let said = words(transcript);
    let mut best: Option<(&Assistant, usize)> = None;
    for a in assistants {
        let Some(phrase) = a.wake_phrase.as_deref() else {
            continue;
        };
        let want = words(phrase);
        if want.is_empty() || want.len() > said.len() || said[..want.len()] != want[..] {
            continue;
        }
        if best.is_none_or(|(_, n)| want.len() > n) {
            best = Some((a, want.len()));
        }
    }
    let (a, n) = best?;
    let rest = after_words(transcript, n);
    let rest = if words(rest).is_empty() { "" } else { rest };
    Some((a, rest.to_string()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn assistant(id: &str, wake: Option<&str>, color: Option<&str>) -> Assistant {
        Assistant {
            id: id.into(),
            name: id.into(),
            job: String::new(),
            voice: None,
            color: color.map(Into::into),
            icon: None,
            template: None,
            session_id: None,
            is_default: false,
            position: 0,
            created_at: String::new(),
            updated_at: String::new(),
            origin_source_id: None,
            origin_slug: None,
            origin_version: None,
            audio_output_id: None,
            speech_rate: 1.0,
            wake_phrase: wake.map(Into::into),
        }
    }

    #[test]
    fn speaker_mic_wake_normalizes_and_strips_the_phrase() {
        assert_eq!(normalize("  Hey,   NOVA! What's up? "), "hey nova whats up");
        let list = vec![
            assistant("nova", Some("Hey Nova"), None),
            assistant("silent", None, None),
            assistant("max", Some("max"), None),
            assistant("maxi", Some("Max, please"), None),
        ];
        let (a, rest) = match_wake("Hey, Nova. Turn on the lights!", &list).unwrap();
        assert_eq!(a.id, "nova");
        assert_eq!(rest, "Turn on the lights!");
        // Only the phrase: an empty request.
        let (a, rest) = match_wake("hey nova.", &list).unwrap();
        assert_eq!(a.id, "nova");
        assert_eq!(rest, "");
        // Not at the start: no match.
        assert!(match_wake("Well hey Nova, hi", &list).is_none());
        // Word boundaries: "maximum" is not "max".
        assert!(match_wake("Maximum volume", &list).is_none());
        // The longest phrase wins.
        let (a, rest) = match_wake("Max, please: what's the time?", &list).unwrap();
        assert_eq!(a.id, "maxi");
        assert_eq!(rest, "what's the time?");
        let (a, rest) = match_wake("MAX what's the time", &list).unwrap();
        assert_eq!(a.id, "max");
        assert_eq!(rest, "what's the time");
        assert!(match_wake("", &list).is_none());
    }
}

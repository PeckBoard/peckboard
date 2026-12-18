//! What a speaker phrase's transcript says about the conversation: whether
//! the user stopped mid-sentence (wait for the rest) and whether they wrapped
//! up ("that's it", "thanks, bye": stop listening until the wake phrase).
//!
//! `looks_unfinished` mirrors `looksUnfinished` in `web/src/voice/text.ts`.

/// Lowercase words, punctuation dropped, apostrophes kept inside a word.
fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() || c == '\'' || c == '\u{2019}' {
            if c == '\u{2019}' {
                cur.push('\'');
            } else {
                cur.extend(c.to_lowercase());
            }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.into_iter()
        .map(|w| w.trim_matches('\'').to_string())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Words a sentence rarely ends on: the speaker is mid-thought.
const UNFINISHED_TAIL: &[&str] = &[
    "and", "but", "or", "nor", "so", "because", "since", "though", "although", "unless", "until",
    "while", "the", "a", "an", "this", "these", "those", "my", "your", "his", "her", "its", "our",
    "their", "some", "any", "every", "to", "of", "for", "with", "in", "on", "at", "by", "from",
    "into", "onto", "about", "like", "than", "as", "that", "which", "who", "whom", "whose",
    "where", "if", "when", "whether", "then", "um", "uh", "er", "erm", "hmm", "is", "are", "was",
    "were", "be", "been", "being", "am", "will", "would", "can", "could", "should", "shall", "may",
    "might", "must", "do", "does", "did", "have", "has", "had", "want", "wanna", "need", "gonna",
    "also", "just", "tell", "ask", "show", "give", "send", "let", "get", "put", "turn", "set",
    "not",
];
const UNFINISHED_PHRASES: &[&str] = &["you know", "i mean", "kind of", "sort of"];

/// Short replies complete on their own.
const COMPLETE_SHORT: &[&str] = &[
    "yes",
    "yeah",
    "yep",
    "yup",
    "sure",
    "no",
    "nope",
    "nah",
    "ok",
    "okay",
    "stop",
    "wait",
    "thanks",
    "thank you",
    "go ahead",
    "do it",
    "sounds good",
    "got it",
    "never mind",
    "cancel",
    "continue",
    "next",
    "correct",
    "right",
    "exactly",
    "perfect",
    "great",
    "cool",
    "fine",
    "done",
    "hello",
    "hi",
    "hey",
    "yes please",
    "no thanks",
    "not now",
    "later",
    "stop that",
    "shut up",
    "bye",
    "goodbye",
];

/// The transcript looks cut off mid-sentence: it ends on a connective,
/// article, auxiliary or filler (a period after one is the speech server's,
/// not the user's), on a comma, dash or ellipsis, or is a short fragment.
pub(crate) fn looks_unfinished(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    if t.ends_with([',', '-', '–', '—', '…']) || t.ends_with("...") {
        return true;
    }
    let w = words(t);
    let Some(last) = w.last() else {
        return false;
    };
    let tail2 = w[w.len().saturating_sub(2)..].join(" ");
    let open =
        UNFINISHED_TAIL.contains(&last.as_str()) || UNFINISHED_PHRASES.contains(&tail2.as_str());
    let trimmed = t.trim_end_matches(['"', '\'', ')', ']']);
    if trimmed.ends_with(['?', '!']) {
        return false;
    }
    if trimmed.ends_with('.') {
        return open;
    }
    if COMPLETE_SHORT.contains(&w.join(" ").as_str()) {
        return false;
    }
    w.len() <= 2 || open
}

/// Words that may surround a wrap-up without changing it ("nope, that's
/// it, thanks").
const SOFT: &[&str] = &[
    "no", "nope", "nah", "ok", "okay", "alright", "um", "uh", "oh", "well", "yeah", "yep", "cool",
    "great", "perfect", "so", "and", "then", "thanks", "thank", "you", "very", "much", "buddy",
    "man", "please", "for", "now", "today", "really", "i", "think", "guess", "awesome", "good",
    "got", "it", "sounds",
];

/// Whole wrap-ups once the soft words around them are gone.
const WRAP_UPS: &[&str] = &[
    "that's it",
    "thats it",
    "that is it",
    "that's all",
    "thats all",
    "that is all",
    "that'll be all",
    "that will be all",
    "that'll be it",
    "that will be it",
    "that's everything",
    "that is everything",
    "bye",
    "bye bye",
    "goodbye",
    "good bye",
    "goodnight",
    "good night",
    "see you",
    "see ya",
    "see you later",
    "talk to you later",
    "later",
    "never mind",
    "nevermind",
    "stop listening",
    "i'm done",
    "im done",
    "we're done",
    "were done",
    "all done",
    "done",
    "nothing else",
    "nothing",
    "i'm good",
    "im good",
    "we're good",
    "all good",
    "that's fine",
    "no more",
    "end conversation",
    "that's enough",
    "enough",
];

/// The user wrapped the conversation up ("that's it", "nope, that's all",
/// "thanks, bye", "never mind"). A bare "no" or "yes" is NOT a wrap-up: it
/// may answer the assistant's question. Thanks on its own is.
pub(crate) fn is_wrap_up(text: &str) -> bool {
    let w = words(text);
    if w.is_empty() || w.len() > 10 {
        return false;
    }
    // Strip soft words from both ends, keeping any wrap-up phrase whole
    // (soft words like "it"/"good" also end wrap-ups).
    let mut lo = 0;
    let mut hi = w.len();
    let joined = |lo: usize, hi: usize| w[lo..hi].join(" ");
    loop {
        if lo < hi && WRAP_UPS.contains(&joined(lo, hi).as_str()) {
            return true;
        }
        // Peel one soft word off the front first, then the back.
        if lo < hi && SOFT.contains(&w[lo].as_str()) && !starts_wrap_up(&w[lo..hi]) {
            lo += 1;
        } else if lo < hi && SOFT.contains(&w[hi - 1].as_str()) {
            hi -= 1;
        } else {
            break;
        }
    }
    if lo < hi {
        return false;
    }
    // Only soft words: a wrap-up when it thanked ("thanks", "ok thank you").
    w.iter().any(|x| x == "thanks" || x == "thank")
}

/// `w` starts with a whole wrap-up phrase.
fn starts_wrap_up(w: &[String]) -> bool {
    (1..=w.len()).any(|n| WRAP_UPS.contains(&w[..n].join(" ").as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_turn_end_unfinished_phrases_wait_for_the_rest() {
        for t in [
            "Can you listen to me speak but not.",
            "Turn off the.",
            "I want to go to the airport and",
            "Tell",
            "so,",
            "Can you",
        ] {
            assert!(looks_unfinished(t), "{t:?} should look unfinished");
        }
        for t in [
            "Turn on the kitchen light.",
            "What's the weather?",
            "yes",
            "no thanks",
            "Give me the weather in Las Vegas",
            "",
        ] {
            assert!(!looks_unfinished(t), "{t:?} should look finished");
        }
    }

    #[test]
    fn speaker_turn_end_wrap_ups_end_the_conversation() {
        for t in [
            "That's it.",
            "Nope, that's it.",
            "Nope, that's all.",
            "Thanks, bye.",
            "Thank you.",
            "No, that's all, thank you.",
            "OK thanks",
            "Never mind.",
            "That's it for now, thanks.",
            "Goodbye!",
            "I'm good, thanks.",
            "Nothing else.",
            "Stop listening.",
            "Thats it buddy",
        ] {
            assert!(is_wrap_up(t), "{t:?} should end the conversation");
        }
        for t in [
            "No.",
            "Yes.",
            "Nope.",
            "OK.",
            "Turn it off.",
            "That's it, now turn on the kitchen light.",
            "Thanks, and can you turn off the lights?",
            "What time is it?",
            "Is that all you know?",
            "",
        ] {
            assert!(!is_wrap_up(t), "{t:?} should NOT end the conversation");
        }
    }
}

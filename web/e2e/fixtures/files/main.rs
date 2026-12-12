//! Fixture for the file browser's code viewer.
use std::collections::HashMap;

/// A tiny word counter.
pub fn count_words(text: &str) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for word in text.split_whitespace() {
        *counts.entry(word.to_lowercase()).or_insert(0) += 1;
    }
    counts
}

fn main() {
    let counts = count_words("the quick brown fox jumps over the lazy dog");
    let total: usize = counts.values().sum();
    println!("{total} words, {} distinct", counts.len());
}

//! What the game's words mean ("Presence", "Onslaught"), as the game's own pop-ups say it. The API
//! lists the words as item texts show them (`GET /v1/keywords`); here they are found in a line.

use std::collections::HashMap;
use std::ops::Range;

use serde::Deserialize;

/// No keyword of the game has more words.
const MOST_WORDS: usize = 6;

#[derive(Deserialize, Debug, Default)]
pub struct Keywords {
    /// A word as a text shows it → its keyword: `Auras` → `Aura`.
    words: HashMap<String, String>,
    /// Keyword → what it is called, and what it means.
    terms: HashMap<String, (String, String)>,
}

impl Keywords {
    pub fn meaning(&self, keyword: &str) -> Option<&(String, String)> {
        self.terms.get(keyword)
    }

    /// The explained words of a line with their keywords, the longest at each place:
    /// `Energy Shield Recharge Rate` before `Energy Shield`.
    pub fn find<'k>(&'k self, text: &str) -> Vec<(Range<usize>, &'k str)> {
        let word = |c: char| c.is_alphanumeric() || c == '\'';
        let word_end = |at: usize| at + text[at..].find(|c| !word(c)).unwrap_or(text.len() - at);
        let (mut out, mut at) = (Vec::new(), 0);
        while let Some(start) = text[at..].find(word).map(|n| at + n) {
            let (mut end, mut best) = (start, None);
            for _ in 0..MOST_WORDS {
                end = word_end(end);
                if let Some(keyword) = self.words.get(&text[start..end]) {
                    best = Some((start..end, keyword.as_str()));
                }
                // Only one space joins the words of a keyword.
                match text[end..].strip_prefix(' ') {
                    Some(next) if next.starts_with(word) => end += 1,
                    _ => break,
                }
            }
            at = best.as_ref().map_or_else(|| word_end(start), |(range, _)| range.end);
            out.extend(best);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_keyword_at_each_word() {
        let k: Keywords = serde_json::from_str(
            r#"{"words": {"Energy Shield": "ES", "Energy Shield Recharge Rate": "Rate", "Presence": "Presence", "Minions": "Minion"},
                "terms": {"Presence": ["Presence", "An area around you."]}}"#,
        )
        .unwrap();
        let look = |text: &str| k.find(text).into_iter().map(|(r, w)| (text[r].to_owned(), w)).collect::<Vec<_>>();
        assert_eq!(look("50% faster Energy Shield Recharge Rate"), [("Energy Shield Recharge Rate".to_owned(), "Rate")]);
        assert_eq!(look("Minions in your Presence have +5 to Energy Shield."), [("Minions".to_owned(), "Minion"), ("Presence".into(), "Presence"), ("Energy Shield".into(), "ES")]);
        assert_eq!(look("Omnipresence é Energy  Shield"), []);
        assert_eq!(k.meaning("Presence").unwrap().1, "An area around you.");
    }
}

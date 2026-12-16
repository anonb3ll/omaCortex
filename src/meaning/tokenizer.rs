//! The BERT WordPiece tokenizer the potion models ship in `tokenizer.json`,
//! reimplemented so the binary needs no tokenizer crate.
//!
//! The pipeline is Hugging Face's `BertNormalizer` (clean the text, space out
//! CJK ideographs, strip accents, lowercase), `BertPreTokenizer` (split on
//! whitespace and on every punctuation character), then greedy
//! longest-match-first WordPiece with a `##` continuation prefix. A word
//! longer than `max_input_chars_per_word`, or one that cannot be covered by
//! vocabulary pieces, becomes the unknown token. Only that exact
//! configuration is accepted; anything else is refused at load time.

use super::unicode;
use serde_json::Value;
use std::collections::HashMap;

pub struct WordPiece {
    vocab: HashMap<String, u32>,
    unk: u32,
    prefix: String,
    max_chars: usize,
}

fn in_ranges(table: &[(u32, u32)], c: char) -> bool {
    let c = c as u32;
    table
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

fn is_whitespace(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || c.is_whitespace()
}

/// Cc, Cf, Co and Cn, except the three whitespace controls.
fn is_other(c: char) -> bool {
    !matches!(c, '\t' | '\n' | '\r') && (c.is_control() || in_ranges(unicode::OTHER, c))
}

fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation() || in_ranges(unicode::PUNCTUATION, c)
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x4E00..=0x9FFF
        | 0x3400..=0x4DBF
        | 0x20000..=0x2A6DF
        | 0x2A700..=0x2B73F
        | 0x2B740..=0x2B81F
        | 0x2B820..=0x2CEAF
        | 0xF900..=0xFAFF
        | 0x2F800..=0x2FA1F)
}

/// Canonical decomposition of one character with its nonspacing marks
/// removed, pushed onto `out`.
fn push_stripped(c: char, out: &mut String) {
    let cp = c as u32;
    if (0xAC00..=0xD7A3).contains(&cp) {
        // Hangul syllables decompose by formula into conjoining jamo.
        let s = cp - 0xAC00;
        let (l, v, t) = (s / 588, (s % 588) / 28, s % 28);
        for j in [0x1100 + l, 0x1161 + v]
            .into_iter()
            .chain((t > 0).then_some(0x11A7 + t))
        {
            out.extend(char::from_u32(j));
        }
        return;
    }
    if in_ranges(unicode::NONSPACING, c) {
        return;
    }
    if let Ok(i) = unicode::STRIP_ONE.binary_search_by_key(&cp, |&(k, _)| k) {
        out.extend(char::from_u32(unicode::STRIP_ONE[i].1));
    } else if let Ok(i) = unicode::STRIP_MANY.binary_search_by_key(&cp, |&(k, _)| k) {
        out.push_str(unicode::STRIP_MANY[i].1);
    } else {
        out.push(c);
    }
}

/// `BertNormalizer` with clean_text, handle_chinese_chars, strip_accents and
/// lowercase all on, in that order.
pub fn normalize(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\0' || c == '\u{fffd}' || is_other(c) {
            continue;
        }
        if is_whitespace(c) {
            cleaned.push(' ');
        } else if is_cjk(c) {
            cleaned.push(' ');
            cleaned.push(c);
            cleaned.push(' ');
        } else {
            cleaned.push(c);
        }
    }
    let mut stripped = String::with_capacity(cleaned.len());
    cleaned
        .chars()
        .for_each(|c| push_stripped(c, &mut stripped));
    stripped.chars().flat_map(char::to_lowercase).collect()
}

/// `BertPreTokenizer`: words split on whitespace, each punctuation
/// character a word of its own.
pub fn pre_tokenize(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        if is_whitespace(c) || is_punctuation(c) {
            if let Some(s) = start.take() {
                words.push(&text[s..i]);
            }
            if !is_whitespace(c) {
                words.push(&text[i..i + c.len_utf8()]);
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        words.push(&text[s..]);
    }
    words
}

impl WordPiece {
    pub fn new(vocab: HashMap<String, u32>, unk_token: &str) -> Result<Self, String> {
        let unk = *vocab
            .get(unk_token)
            .ok_or("tokenizer.json: the unknown token is not in the vocabulary")?;
        Ok(Self {
            vocab,
            unk,
            prefix: "##".into(),
            max_chars: 100,
        })
    }

    /// Read a Hugging Face `tokenizer.json`, refusing any configuration
    /// other than the BERT one this module implements.
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        let bad = |why: &str| format!("tokenizer.json: {why}");
        let j: Value = serde_json::from_slice(bytes).map_err(|e| bad(&e.to_string()))?;
        let n = &j["normalizer"];
        let bert_normalizer = n["type"] == "BertNormalizer"
            && n["clean_text"] == true
            && n["handle_chinese_chars"] == true
            && n["lowercase"] == true
            && (n["strip_accents"].is_null() || n["strip_accents"] == true);
        if !bert_normalizer {
            return Err(bad("unsupported normalizer"));
        }
        if j["pre_tokenizer"]["type"] != "BertPreTokenizer" {
            return Err(bad("unsupported pre-tokenizer"));
        }
        let m = &j["model"];
        if m["type"] != "WordPiece" {
            return Err(bad("unsupported model type"));
        }
        let vocab: HashMap<String, u32> = m["vocab"]
            .as_object()
            .ok_or_else(|| bad("no vocabulary"))?
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), u32::try_from(v.as_u64()?).ok()?)))
            .collect();
        let mut wp = Self::new(vocab, m["unk_token"].as_str().unwrap_or("[UNK]"))?;
        if let Some(p) = m["continuing_subword_prefix"].as_str() {
            wp.prefix = p.to_string();
        }
        if let Some(n) = m["max_input_chars_per_word"].as_u64() {
            wp.max_chars = n as usize;
        }
        Ok(wp)
    }

    pub fn unk(&self) -> u32 {
        self.unk
    }

    #[cfg(test)]
    pub fn vocab(&self) -> &HashMap<String, u32> {
        &self.vocab
    }

    fn word(&self, word: &str, out: &mut Vec<u32>) {
        if word.chars().count() > self.max_chars {
            out.push(self.unk);
            return;
        }
        let mark = out.len();
        let mut start = 0;
        let mut piece = String::new();
        while start < word.len() {
            let mut end = word.len();
            let mut found = None;
            while end > start {
                piece.clear();
                if start > 0 {
                    piece.push_str(&self.prefix);
                }
                piece.push_str(&word[start..end]);
                if let Some(&id) = self.vocab.get(&piece) {
                    found = Some(id);
                    break;
                }
                // Step back one character, not one byte.
                end = word[..end].char_indices().last().map_or(start, |(i, _)| i);
            }
            let Some(id) = found else {
                out.truncate(mark);
                out.push(self.unk);
                return;
            };
            out.push(id);
            start = end;
        }
    }

    /// Token ids for `text`, without special tokens.
    pub fn encode(&self, text: &str) -> Vec<u32> {
        let normalized = normalize(text);
        let mut ids = Vec::new();
        for w in pre_tokenize(&normalized) {
            self.word(w, &mut ids);
        }
        ids
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    include!("tokenizer_reference.rs");

    /// The reference tokenizer (Hugging Face `tokenizers` 0.23.3 loading
    /// potion-base-8M's tokenizer.json) produced these ids. The vocabulary
    /// here is every piece of the real one that could match inside these
    /// words, with its real id, so greedy longest-match is exercised.
    #[test]
    fn matches_the_reference_tokenizer() {
        let vocab = REFERENCE_VOCAB
            .iter()
            .map(|(t, id)| ((*t).to_string(), *id))
            .collect();
        let wp = WordPiece::new(vocab, "[UNK]").unwrap();
        assert_reference_ids(&wp);
    }

    pub(in crate::meaning) fn assert_reference_ids(wp: &WordPiece) {
        for (text, want) in REFERENCE_IDS {
            assert_eq!(wp.encode(text), *want, "{text:?}");
        }
    }

    #[test]
    fn normalizes_like_bert() {
        assert_eq!(normalize("Café\tDÉJÀ\u{200b}vu"), "cafe dejavu");
        assert_eq!(normalize("İ"), "i");
        assert_eq!(normalize("中文"), " 中  文 ");
        assert_eq!(normalize("한"), "\u{1112}\u{1161}\u{11ab}");
        assert_eq!(pre_tokenize("a,b  c!"), ["a", ",", "b", "c", "!"]);
    }

    #[test]
    fn refuses_other_tokenizers() {
        let json = |normalizer: &str, pre: &str, model: &str| {
            format!(
                r#"{{"normalizer": {normalizer}, "pre_tokenizer": {{"type": "{pre}"}},
                "model": {{"type": "{model}", "unk_token": "[UNK]", "vocab": {{"[UNK]": 0, "a": 1}}}}}}"#
            )
        };
        let bert = r#"{"type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": true, "strip_accents": null, "lowercase": true}"#;
        let ok = WordPiece::from_json(json(bert, "BertPreTokenizer", "WordPiece").as_bytes());
        assert_eq!(ok.unwrap().encode("A b"), [1, 0]);
        let cased = bert.replace(r#""lowercase": true"#, r#""lowercase": false"#);
        for bad in [
            json(&cased, "BertPreTokenizer", "WordPiece"),
            json(bert, "Whitespace", "WordPiece"),
            json(bert, "BertPreTokenizer", "BPE"),
            "not json".to_string(),
        ] {
            assert!(WordPiece::from_json(bad.as_bytes()).is_err(), "{bad}");
        }
    }
}

//! Clean-room byte-level BPE tokenizer of the GPT-2 / BART family (`vocab.json` + `merges.txt`), as Florence-2's
//! language model reads and writes text (AI captions, issue #1945).
//!
//! Written from the published scheme (Radford et al. 2019, "Language Models are Unsupervised Multitask Learners",
//! section 2.2; Lewis et al. 2020 for BART's use of it): text is split into words with their leading space (letters,
//! digits, other symbols, and English contractions), each word's UTF-8 bytes are mapped through the printable
//! 256-entry byte table (so a space is `Ġ`), adjacent symbols are merged in `merges.txt` rank order, and the result is
//! looked up in `vocab.json`. Decoding maps tokens back through the byte table. Unlike CLIP's tokenizer there is no
//! lower-casing and no end-of-word marker.

use std::collections::HashMap;
use std::path::Path;

use crate::tokenizer::{MAX_QUERY_BYTES, TokenizerError, build_byte_encoder, clamp_utf8, read_bounded};

/// Most symbols one word may have before it is merged (bounds the work on hostile input).
const MAX_WORD_SYMBOLS: usize = 256;
/// Most token ids [`BartTokenizer::decode`] reads.
pub const MAX_DECODE_IDS: usize = 4096;

/// A GPT-2 / BART byte-level BPE tokenizer.
#[derive(Debug, Clone)]
pub struct BartTokenizer {
    vocab: HashMap<String, u32>,
    tokens: HashMap<u32, String>,
    ranks: HashMap<(String, String), usize>,
    byte_encoder: [char; 256],
    byte_decoder: HashMap<char, u8>,
    pub bos_id: u32,
    pub pad_id: u32,
    pub eos_id: u32,
}

impl BartTokenizer {
    /// Load `vocab.json` and `merges.txt` from `dir`.
    pub fn load(dir: &Path) -> Result<Self, TokenizerError> {
        let vocab = read_bounded(&dir.join("vocab.json"))?;
        let merges = read_bounded(&dir.join("merges.txt"))?;
        let merges = std::str::from_utf8(&merges).map_err(|e| TokenizerError::InvalidMerge { line: 0, reason: e.to_string() })?;
        Self::from_json_and_merges(&vocab, merges)
    }

    pub fn from_json_and_merges(vocab_json: &[u8], merges_txt: &str) -> Result<Self, TokenizerError> {
        let vocab: HashMap<String, u32> = serde_json::from_slice(vocab_json).map_err(|e| TokenizerError::InvalidVocab(e.to_string()))?;
        if vocab.is_empty() {
            return Err(TokenizerError::InvalidVocab("empty vocabulary".into()));
        }
        let id = |t: &'static str| vocab.get(t).copied().ok_or(TokenizerError::MissingSpecialToken(t));
        let (bos_id, pad_id, eos_id) = (id("<s>")?, id("<pad>")?, id("</s>")?);
        let mut ranks = HashMap::new();
        let mut rank = 0usize;
        for (i, line) in merges_txt.lines().enumerate() {
            let line = line.trim_end_matches('\r');
            if line.trim().is_empty() || line.starts_with("#version") {
                continue;
            }
            let mut parts = line.split(' ');
            match (parts.next(), parts.next(), parts.next()) {
                (Some(a), Some(b), None) if !a.is_empty() && !b.is_empty() => {
                    ranks.entry((a.to_string(), b.to_string())).or_insert(rank);
                    rank += 1;
                }
                _ => return Err(TokenizerError::InvalidMerge { line: i + 1, reason: "expected two space-separated symbols".into() }),
            }
        }
        let tokens = vocab.iter().map(|(t, &i)| (i, t.clone())).collect();
        let byte_encoder = build_byte_encoder();
        let byte_decoder = byte_encoder.iter().enumerate().filter_map(|(b, &c)| u8::try_from(b).ok().map(|b| (c, b))).collect();
        Ok(BartTokenizer { vocab, tokens, ranks, byte_encoder, byte_decoder, bos_id, pad_id, eos_id })
    }

    pub fn vocab_size(&self) -> usize {
        self.vocab.len()
    }

    /// `<s>` + the tokens of `text` + `</s>`. A piece the vocabulary lacks (it can't happen with a complete byte-level
    /// vocabulary) is left out.
    pub fn encode(&self, text: &str) -> Vec<u32> {
        let text = clamp_utf8(text, MAX_QUERY_BYTES);
        let mut ids = vec![self.bos_id];
        for word in pre_tokenize(text) {
            let mapped: Vec<String> = word.bytes().map(|b| self.byte_encoder[usize::from(b)].to_string()).collect();
            for piece in self.bpe(mapped) {
                if let Some(&id) = self.vocab.get(&piece) {
                    ids.push(id);
                }
            }
        }
        ids.push(self.eos_id);
        ids
    }

    fn bpe(&self, mut symbols: Vec<String>) -> Vec<String> {
        if symbols.len() > MAX_WORD_SYMBOLS {
            return symbols;
        }
        while symbols.len() > 1 {
            let best = symbols
                .windows(2)
                .enumerate()
                .filter_map(|(i, w)| match w {
                    [a, b] => self.ranks.get(&(a.clone(), b.clone())).map(|&r| (r, i)),
                    _ => None,
                })
                .min();
            let Some((_, i)) = best else { break };
            let (Some(a), Some(b)) = (symbols.get(i).cloned(), symbols.get(i + 1).cloned()) else { break };
            // merge every occurrence of this pair, left to right
            let mut merged = Vec::with_capacity(symbols.len());
            let mut j = 0;
            while j < symbols.len() {
                if j + 1 < symbols.len() && symbols.get(j) == Some(&a) && symbols.get(j + 1) == Some(&b) {
                    merged.push(format!("{a}{b}"));
                    j += 2;
                } else {
                    if let Some(s) = symbols.get(j) {
                        merged.push(s.clone());
                    }
                    j += 1;
                }
            }
            symbols = merged;
        }
        symbols
    }

    /// The text of `ids`, without special tokens (`<s>`, `</s>`, `<pad>`, `<unk>` and added tokens such as Florence's
    /// `<loc_…>`) and trimmed. Bytes that don't form UTF-8 are replaced.
    pub fn decode(&self, ids: &[u32]) -> String {
        let mut bytes = Vec::new();
        for &id in ids.iter().take(MAX_DECODE_IDS) {
            if id == self.bos_id || id == self.eos_id || id == self.pad_id {
                continue;
            }
            let Some(tok) = self.tokens.get(&id) else { continue };
            if tok.starts_with('<') && tok.ends_with('>') && tok.len() > 2 {
                continue;
            }
            for c in tok.chars() {
                match self.byte_decoder.get(&c) {
                    Some(&b) => bytes.push(b),
                    None => {
                        let mut buf = [0u8; 4];
                        bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                    }
                }
            }
        }
        String::from_utf8_lossy(&bytes).trim().to_string()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Letter,
    Digit,
    Space,
    Other,
}

fn class(c: char) -> Class {
    if c.is_alphabetic() {
        Class::Letter
    } else if c.is_numeric() {
        Class::Digit
    } else if c.is_whitespace() {
        Class::Space
    } else {
        Class::Other
    }
}

/// GPT-2's word split: `'s 't 're 've 'm 'll 'd`, then runs of letters, of digits or of other symbols, each with the
/// one space before it; spaces not followed by a word stay a run of their own.
fn pre_tokenize(text: &str) -> Vec<&str> {
    const CONTRACTIONS: [&str; 7] = ["'s", "'t", "'re", "'ve", "'m", "'ll", "'d"];
    let mut out = Vec::new();
    let mut i = 0;
    let len = text.len();
    while i < len {
        let rest = text.get(i..).unwrap_or("");
        if let Some(c) = CONTRACTIONS.iter().find(|c| rest.starts_with(**c)) {
            out.push(text.get(i..i + c.len()).unwrap_or(""));
            i += c.len();
            continue;
        }
        let mut chars = rest.char_indices();
        let Some((_, first)) = chars.next() else { break };
        let mut start_class = class(first);
        let mut body_start = 0;
        if first == ' ' {
            // a space joins the word after it
            if let Some((off, next)) = rest.char_indices().nth(1)
                && class(next) != Class::Space
            {
                start_class = class(next);
                body_start = off;
            }
        }
        let mut end = rest.len();
        if start_class == Class::Space {
            // a run of spaces, leaving the last one for the word after it
            let mut last_space_start = 0;
            for (j, (off, c)) in rest.char_indices().enumerate() {
                if class(c) != Class::Space {
                    end = if j > 1 { last_space_start } else { off };
                    break;
                }
                last_space_start = off;
            }
        } else {
            for (off, c) in rest.char_indices().skip_while(|(off, _)| *off <= body_start) {
                if class(c) != start_class {
                    end = off;
                    break;
                }
            }
        }
        let end = end.max(first.len_utf8());
        out.push(text.get(i..i + end).unwrap_or(""));
        i += end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny() -> BartTokenizer {
        // a byte-level vocabulary for "Hello world, it's 42" and a few merges
        let enc = build_byte_encoder();
        let mut vocab: HashMap<String, u32> = HashMap::new();
        for (i, t) in ["<s>", "<pad>", "</s>", "<unk>"].iter().enumerate() {
            vocab.insert((*t).to_string(), i as u32);
        }
        for b in 0..=255u8 {
            let n = vocab.len() as u32;
            vocab.insert(enc[usize::from(b)].to_string(), n);
        }
        for t in ["He", "ll", "Hell", "Hello", "Ġw", "Ġwor", "Ġworld", "<loc_1>"] {
            let n = vocab.len() as u32;
            vocab.insert(t.to_string(), n);
        }
        let merges = "#version: 0.2\nH e\nl l\nHe ll\nHell o\nĠ w\nĠw o\nĠwo r\nĠwor l\nĠworl d\n";
        let vocab_json = serde_json::to_vec(&vocab).unwrap();
        // ("Ġwo", "Ġworl" are not in the vocabulary: merges past them still apply)
        BartTokenizer::from_json_and_merges(&vocab_json, merges).unwrap()
    }

    #[test]
    fn words_keep_their_space_and_contractions_split() {
        assert_eq!(pre_tokenize("Hello world, it's 42"), vec!["Hello", " world", ",", " it", "'s", " 42"]);
        assert_eq!(pre_tokenize("a  b"), vec!["a", " ", " b"]);
        assert_eq!(pre_tokenize("  "), vec!["  "]);
        assert_eq!(pre_tokenize("é ü"), vec!["é", " ü"]);
    }

    #[test]
    fn encodes_merged_words_and_decodes_them_back() {
        let t = tiny();
        let ids = t.encode("Hello world, it's 42");
        assert_eq!(ids.first(), Some(&t.bos_id));
        assert_eq!(ids.last(), Some(&t.eos_id));
        assert_eq!(t.tokens.get(&ids[1]).map(String::as_str), Some("Hello"));
        assert_eq!(t.tokens.get(&ids[2]).map(String::as_str), Some("Ġworld"));
        assert_eq!(t.decode(&ids), "Hello world, it's 42");
        // added tokens (Florence's locations) and specials are left out
        let loc = *t.vocab.get("<loc_1>").unwrap();
        assert_eq!(t.decode(&[t.bos_id, loc, ids[1], t.eos_id, t.pad_id]), "Hello");
    }

    #[test]
    fn hostile_input_never_panics() {
        let t = tiny();
        let long = "x".repeat(100_000);
        assert!(t.encode(&long).len() <= MAX_QUERY_BYTES + 2);
        assert_eq!(t.decode(&[u32::MAX, 999_999]), "");
        let _ = t.encode("\u{0}\u{FFFF}🦀 'll'''");
        assert!(BartTokenizer::from_json_and_merges(b"{}", "").is_err());
        assert!(BartTokenizer::from_json_and_merges(b"[1]", "").is_err());
        assert!(BartTokenizer::from_json_and_merges(br#"{"<s>":0,"<pad>":1,"</s>":2}"#, "a b c\n").is_err());
    }
}

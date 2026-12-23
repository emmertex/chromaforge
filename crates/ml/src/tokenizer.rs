//! Clean-room CLIP byte-level BPE tokenizer (`vocab.json` + `merges.txt`).
//!
//! Built from the CLIP paper (Radford et al., ICML 2021) and the standard CLIP BPE specification:
//! whitespace-normalized lowercase text is split into contractions, letter runs, single digits and punctuation runs;
//! each token's UTF-8 bytes are mapped through the 256-entry printable byte table, the final character of each word
//! carries `</w>`, and adjacent symbol pairs are merged in `merges.txt` rank order before looking up token IDs in
//! `vocab.json`.

use std::collections::HashMap;
use std::path::Path;

use thiserror::Error;

/// Default CLIP context window length (`77` tokens including BOS and EOS).
pub const DEFAULT_CONTEXT_LEN: usize = 77;

/// Maximum accepted `vocab.json` or `merges.txt` size (16 MiB).
pub const MAX_TOKENIZER_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum input query length in bytes accepted by [`Tokenizer::encode`].
pub const MAX_QUERY_BYTES: usize = 8 * 1024;

/// Most BPE symbols one word may have and still be merged (bounds the work on hostile input). A longer word is not
/// merged: its single-byte symbols are looked up as they are, so no byte of it is lost. [`merge_symbols`] is the one
/// place this rule lives, for the CLIP and the BART tokenizer alike.
const MAX_WORD_SYMBOLS: usize = 256;

/// The special tokens CLIP's pattern keeps whole. [`Tokenizer::encode`] drops them again.
const SPECIALS: [&str; 2] = ["<|startoftext|>", "<|endoftext|>"];

/// Merge ranks of `merges.txt`: the pair of adjacent symbols that merges, and its rank (the lower merges first).
pub(crate) type MergeRanks = HashMap<(String, String), usize>;

#[derive(Debug, Error)]
pub enum TokenizerError {
    #[error("cannot read tokenizer file {path}: {message}")]
    Io { path: String, message: String },
    #[error("tokenizer file {path} exceeds {MAX_TOKENIZER_FILE_BYTES} bytes")]
    TooLarge { path: String },
    #[error("invalid vocab.json: {0}")]
    InvalidVocab(String),
    #[error("missing special token {0:?} in vocab.json")]
    MissingSpecialToken(&'static str),
    #[error("invalid merges.txt line {line}: {reason}")]
    InvalidMerge { line: usize, reason: String },
}

/// Parses a `merges.txt` (the `#version` line, blank lines and the rank-ordered pairs, two symbols to a line). The one
/// parser of the CLIP and the BART tokenizer, so a file is read the same way by both. A pair listed twice keeps the
/// rank of its first line.
pub(crate) fn parse_merges(text: &str) -> Result<MergeRanks, TokenizerError> {
    let mut ranks = HashMap::new();
    let mut rank = 0usize;
    for (line_idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("#version") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(first), Some(second)) = (parts.next(), parts.next()) else {
            return Err(TokenizerError::InvalidMerge { line: line_idx + 1, reason: "expected two whitespace-separated tokens".into() });
        };
        if parts.next().is_some() {
            return Err(TokenizerError::InvalidMerge { line: line_idx + 1, reason: "unexpected third column in merge rule".into() });
        }
        ranks.entry((first.to_string(), second.to_string())).or_insert(rank);
        rank += 1;
    }
    Ok(ranks)
}

/// Merges the adjacent pairs of `symbols` in `ranks` order, lowest rank first, every occurrence of the pair at once,
/// until none is left. More than [`MAX_WORD_SYMBOLS`] symbols come back as they are.
pub(crate) fn merge_symbols(ranks: &MergeRanks, mut symbols: Vec<String>) -> Vec<String> {
    if symbols.len() > MAX_WORD_SYMBOLS {
        return symbols;
    }
    while symbols.len() > 1 {
        let best = symbols
            .windows(2)
            .enumerate()
            .filter_map(|(i, w)| match w {
                [a, b] => ranks.get(&(a.clone(), b.clone())).map(|&r| (r, i)),
                _ => None,
            })
            .min();
        let Some((_, i)) = best else { break };
        let (Some(a), Some(b)) = (symbols.get(i).cloned(), symbols.get(i + 1).cloned()) else { break };
        let mut merged = Vec::with_capacity(symbols.len());
        let mut j = 0;
        while let Some(s) = symbols.get(j) {
            if *s == a && symbols.get(j + 1) == Some(&b) {
                merged.push(format!("{a}{b}"));
                j += 2;
            } else {
                merged.push(s.clone());
                j += 1;
            }
        }
        symbols = merged;
    }
    symbols
}

/// Tokenized and padded prompt ready for the CLIP text transformer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedText {
    /// Padded token IDs of length `context_len`.
    pub ids: Vec<u32>,
    /// Index of the `<|endoftext|>` token in `ids` (`1..context_len`), used to pool the text representation.
    pub eos_index: usize,
    /// Whether the text was cut to fit the context window (tokens past it are not in `ids`) or its first
    /// [`MAX_QUERY_BYTES`] bytes were all that was read.
    pub truncated: bool,
}

/// CLIP byte-level BPE tokenizer.
///
/// `lcc_segment::tokenizer::Tokenizer` is the same algorithm for SAM 3 and OWLv2 (the two cannot share code without a new
/// crate edge); the `clip_tokenizer_parity` test in `lcc-engine` feeds both the same vocabulary, merges and inputs. They
/// agree on every input except these deliberate differences:
///
/// - a piece the vocabulary lacks is left out here; `lcc_segment` writes the end token for it, as the reference does.
///   It cannot happen with the real vocabulary, which holds every byte symbol and every merge result.
/// - the start and end ids are read from the vocabulary here; `lcc_segment` checks they are the CLIP ones (49406, 49407).
/// - a context under 4 is raised to 4 here; `lcc_segment` raises it to 2.
#[derive(Debug, Clone)]
pub struct Tokenizer {
    vocab: HashMap<String, u32>,
    bpe_ranks: MergeRanks,
    byte_encoder: [char; 256],
    bos_id: u32,
    eos_id: u32,
    context_len: usize,
}

impl Tokenizer {
    /// Load `vocab.json` and `merges.txt` from `dir`.
    pub fn load(dir: &Path) -> Result<Self, TokenizerError> {
        let vocab_bytes = read_bounded(&dir.join("vocab.json"))?;
        let merges = read_bounded_text(&dir.join("merges.txt"))?;
        Self::from_json_and_merges(&vocab_bytes, &merges, DEFAULT_CONTEXT_LEN)
    }

    /// Parse `vocab.json` bytes and `merges.txt` text with a custom `context_len`.
    pub fn from_json_and_merges(vocab_json: &[u8], merges_txt: &str, context_len: usize) -> Result<Self, TokenizerError> {
        if vocab_json.len() as u64 > MAX_TOKENIZER_FILE_BYTES {
            return Err(TokenizerError::TooLarge { path: "vocab.json".into() });
        }
        if merges_txt.len() as u64 > MAX_TOKENIZER_FILE_BYTES {
            return Err(TokenizerError::TooLarge { path: "merges.txt".into() });
        }
        let vocab: HashMap<String, u32> = serde_json::from_slice(vocab_json).map_err(|e| TokenizerError::InvalidVocab(e.to_string()))?;
        if vocab.is_empty() {
            return Err(TokenizerError::InvalidVocab("empty vocabulary".into()));
        }
        let bos_id = *vocab.get("<|startoftext|>").ok_or(TokenizerError::MissingSpecialToken("<|startoftext|>"))?;
        let eos_id = *vocab.get("<|endoftext|>").ok_or(TokenizerError::MissingSpecialToken("<|endoftext|>"))?;

        let bpe_ranks = parse_merges(merges_txt)?;

        Ok(Self { vocab, bpe_ranks, byte_encoder: build_byte_encoder(), bos_id, eos_id, context_len: context_len.max(4) })
    }

    pub fn bos_id(&self) -> u32 {
        self.bos_id
    }

    pub fn eos_id(&self) -> u32 {
        self.eos_id
    }

    pub fn context_len(&self) -> usize {
        self.context_len
    }

    pub fn vocab_size(&self) -> usize {
        self.vocab.len()
    }

    /// Encode `text` into a padded sequence of length `context_len` with `<|startoftext|>` at index 0 and
    /// `<|endoftext|>` at `eos_index`. A literal `<|startoftext|>` or `<|endoftext|>` in `text` is dropped, so a
    /// query can't plant a sequence boundary of its own; a piece the vocabulary lacks is dropped too.
    pub fn encode(&self, text: &str) -> EncodedText {
        let capped = clamp_utf8(text, MAX_QUERY_BYTES);
        let mut truncated = capped.len() < text.len();
        let cleaned = clean_whitespace_and_lowercase(capped);
        let max_body = self.context_len.saturating_sub(2);
        let mut ids = Vec::with_capacity(self.context_len);
        ids.push(self.bos_id);

        'words: for word in pre_tokenize(&cleaned) {
            if SPECIALS.contains(&word) {
                continue;
            }
            let mut symbols: Vec<String> =
                word.bytes().map(|b| self.byte_encoder.get(usize::from(b)).copied().unwrap_or('\u{FFFD}').to_string()).collect();
            if let Some(last) = symbols.last_mut() {
                last.push_str("</w>");
            }
            for piece in merge_symbols(&self.bpe_ranks, symbols) {
                if let Some(&id) = self.vocab.get(&piece) {
                    // `ids` holds the start token too: the body is full at `max_body` ids after it
                    if ids.len() > max_body {
                        truncated = true;
                        break 'words;
                    }
                    ids.push(id);
                }
            }
        }

        let eos_index = ids.len().min(self.context_len.saturating_sub(1));
        ids.push(self.eos_id);
        ids.resize(self.context_len, self.eos_id);
        if truncated {
            // the callers (`Clip` text embedding) take the ids only: this is where a cut prompt is reported
            log::warn!(
                "clip: text of {} bytes cut: only its first {} tokens (at most {MAX_QUERY_BYTES} bytes) are read",
                text.len(),
                self.context_len.saturating_sub(2)
            );
        }
        EncodedText { ids, eos_index, truncated }
    }
}

/// A tokenizer file's bytes: a plain file of at most [`MAX_TOKENIZER_FILE_BYTES`] (a FIFO or a device is not opened).
pub(crate) fn read_bounded(path: &Path) -> Result<Vec<u8>, TokenizerError> {
    lcc_readcap::read(path, MAX_TOKENIZER_FILE_BYTES).map_err(|e| match e {
        lcc_readcap::ReadError::TooLarge(_) => TokenizerError::TooLarge { path: path.display().to_string() },
        e => TokenizerError::Io { path: path.display().to_string(), message: e.to_string() },
    })
}

/// [`read_bounded`] as text.
pub(crate) fn read_bounded_text(path: &Path) -> Result<String, TokenizerError> {
    let bytes = read_bounded(path)?;
    String::from_utf8(bytes).map_err(|e| TokenizerError::Io { path: path.display().to_string(), message: e.to_string() })
}

pub(crate) fn clamp_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or("")
}

fn clean_whitespace_and_lowercase(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Split lowercase text according to CLIP's pattern:
/// `<|startoftext|>|<|endoftext|>|'s|'t|'re|'ve|'m|'ll|'d|[\p{L}]+|[\p{N}]|[^\s\p{L}\p{N}]+`
fn pre_tokenize(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < text.len() {
        let Some(rest) = text.get(i..) else {
            break;
        };
        let Some(first) = rest.chars().next() else {
            break;
        };
        if first.is_whitespace() {
            i += first.len_utf8();
            continue;
        }
        // Special tokens
        if let Some(special) = SPECIALS.iter().copied().find(|special| rest.starts_with(*special)) {
            tokens.push(special);
            i += special.len();
            continue;
        }
        // Contractions
        if first == '\'' {
            let mut matched_contraction: Option<&str> = None;
            for c in ["'re", "'ve", "'ll", "'s", "'t", "'m", "'d"] {
                if rest.starts_with(c) {
                    matched_contraction = Some(c);
                    break;
                }
            }
            if let Some(c) = matched_contraction {
                tokens.push(c);
                i += c.len();
                continue;
            }
        }
        // Letter sequence [\p{L}]+
        if first.is_alphabetic() {
            let mut end = i + first.len_utf8();
            while let Some(sub) = text.get(end..) {
                let Some(ch) = sub.chars().next() else {
                    break;
                };
                if ch.is_alphabetic() {
                    end += ch.len_utf8();
                } else {
                    break;
                }
            }
            if let Some(slice) = text.get(i..end) {
                tokens.push(slice);
            }
            i = end;
            continue;
        }
        // Single numeric character [\p{N}]
        if first.is_numeric() {
            let end = i + first.len_utf8();
            if let Some(slice) = text.get(i..end) {
                tokens.push(slice);
            }
            i = end;
            continue;
        }
        // Non-whitespace, non-letter, non-numeric run [^\s\p{L}\p{N}]+
        let mut end = i + first.len_utf8();
        while let Some(sub) = text.get(end..) {
            let Some(ch) = sub.chars().next() else {
                break;
            };
            if !ch.is_whitespace() && !ch.is_alphabetic() && !ch.is_numeric() {
                end += ch.len_utf8();
            } else {
                break;
            }
        }
        if let Some(slice) = text.get(i..end) {
            tokens.push(slice);
        }
        i = end;
    }
    tokens
}

/// Standard 256-entry printable byte-to-Unicode lookup table used by GPT-2 / CLIP BPE.
pub(crate) fn build_byte_encoder() -> [char; 256] {
    let mut table = ['\0'; 256];
    let mut extra = 0u32;
    for b in 0u16..256 {
        let direct = (b'!' as u16..=b'~' as u16).contains(&b) || (0xA1..=0xAC).contains(&b) || (0xAE..=0xFF).contains(&b);
        let ch = if direct {
            char::from_u32(b as u32).unwrap_or('\u{FFFD}')
        } else {
            let c = char::from_u32(256 + extra).unwrap_or('\u{FFFD}');
            extra += 1;
            c
        };
        table[b as usize] = ch;
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tokenizer() -> Tokenizer {
        let vocab_json = br#"{
            "s": 1,
            "u": 2,
            "n": 3,
            "s</w>": 4,
            "n</w>": 5,
            "su": 6,
            "sun</w>": 7,
            "cat</w>": 8,
            "c": 9,
            "a": 10,
            "t</w>": 11,
            "ca": 12,
            "<|startoftext|>": 13,
            "<|endoftext|>": 14
        }"#;
        let merges = "#version: 0.2\ns u\nsu n</w>\nc a\nca t</w>\n";
        Tokenizer::from_json_and_merges(vocab_json, merges, 8).unwrap()
    }

    #[test]
    fn merges_bpe_tokens_and_tracks_eos_position() {
        let tok = sample_tokenizer();
        let enc = tok.encode("  Sun   CAT  ");
        assert_eq!(enc.ids.len(), 8);
        assert_eq!(enc.ids[0], 13);
        assert_eq!(enc.ids[1], 7);
        assert_eq!(enc.ids[2], 8);
        assert_eq!(enc.ids[3], 14);
        assert_eq!(enc.eos_index, 3);
    }

    #[test]
    fn truncates_long_queries_cleanly_without_panicking() {
        let tok = sample_tokenizer();
        let long = "sun cat ".repeat(2000);
        let enc = tok.encode(&long);
        assert_eq!(enc.ids.len(), 8);
        assert_eq!(enc.ids[0], 13);
        assert_eq!(enc.eos_index, 7);
        assert_eq!(enc.ids[enc.eos_index], 14);
        assert!(enc.truncated);
        assert!(!tok.encode("sun cat").truncated);
    }

    /// Context 8 holds the start token, up to 6 tokens and the end token: 5 and 6 words fit, a 7th is cut and says so.
    #[test]
    fn the_body_is_cut_at_the_context_window_and_says_so() {
        let tok = sample_tokenizer();
        for (words, eos_index, truncated) in [(4usize, 5usize, false), (5, 6, false), (6, 7, false), (7, 7, true), (8, 7, true)] {
            let text = ["sun", "cat"].iter().cycle().take(words).copied().collect::<Vec<_>>().join(" ");
            let enc = tok.encode(&text);
            assert_eq!(enc.ids.len(), 8, "{words} words");
            assert_eq!((enc.eos_index, enc.truncated), (eos_index, truncated), "{words} words");
            assert_eq!(enc.ids[eos_index], 14, "{words} words: the end token follows the body");
            let want: Vec<u32> = [7, 8].iter().cycle().take(words.min(6)).copied().collect();
            assert_eq!(enc.ids[1..=want.len()], want[..], "{words} words: the first words stay, in order");
        }
        // a query is read to its first 8 KiB; past that it says so
        let at = "sun ".repeat(MAX_QUERY_BYTES / 4);
        assert_eq!(at.len(), MAX_QUERY_BYTES);
        assert!(tok.encode(&at).truncated, "(it is cut by the window too)");
        let wide = Tokenizer::from_json_and_merges(br#"{"<|startoftext|>": 1, "<|endoftext|>": 2, "a</w>": 3}"#, "", 4).unwrap();
        assert!(!wide.encode("a ").truncated);
        assert!(wide.encode(&format!("{}a", "a".repeat(MAX_QUERY_BYTES))).truncated, "past the byte cap");
        assert!(!wide.encode(&"a".repeat(MAX_QUERY_BYTES)).truncated, "exactly the byte cap");
    }

    #[test]
    fn a_query_is_cut_at_a_character_boundary() {
        let s = "ab\u{20AC}cd"; // the euro sign is 3 bytes: 2..5
        assert_eq!(clamp_utf8(s, 99), s);
        assert_eq!(clamp_utf8(s, 6), "ab\u{20AC}c");
        assert_eq!(clamp_utf8(s, 5), "ab\u{20AC}");
        assert_eq!(clamp_utf8(s, 4), "ab", "inside the character: back to its start");
        assert_eq!(clamp_utf8(s, 3), "ab");
        assert_eq!(clamp_utf8(s, 2), "ab");
        assert_eq!(clamp_utf8(s, 1), "a");
        assert_eq!(clamp_utf8("\u{20AC}", 2), "", "no whole character fits");
        assert_eq!(clamp_utf8("", 0), "");
        // a long run of 4-byte characters never splits one
        let crabs = "\u{1F980}".repeat(MAX_QUERY_BYTES);
        let cut = clamp_utf8(&crabs, MAX_QUERY_BYTES);
        assert_eq!(cut.len(), MAX_QUERY_BYTES);
        assert_eq!(clamp_utf8(&crabs, MAX_QUERY_BYTES - 1).len(), MAX_QUERY_BYTES - 4);
    }

    /// The printable byte table of GPT-2 and CLIP, at its known entries: a byte that prints as itself, and the first
    /// bytes that don't (control characters, space, DEL and the Latin-1 gap), each moved above U+00FF in order.
    #[test]
    fn the_byte_table_is_the_standard_one() {
        let t = build_byte_encoder();
        for b in [b'!', b'A', b'~', 0xA1, 0xAC, 0xAE, 0xFF] {
            assert_eq!(t[usize::from(b)], char::from(b), "byte {b:#x} stands for itself");
        }
        assert_eq!(t[0x00], '\u{100}');
        assert_eq!(t[0x09], '\u{109}');
        assert_eq!(t[0x0A], '\u{10A}', "a newline is U+010A");
        assert_eq!(t[0x20], '\u{120}', "a space is U+0120");
        assert_eq!(t[0x7F], '\u{121}');
        assert_eq!(t[0x80], '\u{122}');
        assert_eq!(t[0xA0], '\u{142}');
        assert_eq!(t[0xAD], '\u{143}');
        let distinct: std::collections::HashSet<char> = t.iter().copied().collect();
        assert_eq!(distinct.len(), 256, "no two bytes share a character");
    }

    #[test]
    fn the_start_and_end_tokens_in_a_query_are_dropped() {
        let tok = sample_tokenizer();
        let plain = tok.encode("sun cat");
        assert_eq!(tok.encode("sun <|endoftext|> cat"), plain);
        assert_eq!(tok.encode("<|startoftext|>sun<|endoftext|>cat"), plain);
        assert_eq!(tok.encode("<|STARTOFTEXT|> sun <|EndOfText|> cat"), plain, "(lower-cased first)");
    }

    /// Pins what a piece the vocabulary lacks does: it is left out, with no unknown-token id.
    #[test]
    fn a_piece_the_vocabulary_lacks_is_left_out() {
        let tok = sample_tokenizer();
        let enc = tok.encode("dog sun");
        assert_eq!(&enc.ids[..3], &[13, 7, 14], "{enc:?}");
        assert_eq!(tok.encode("dog").ids[..2], [13, 14]);
    }

    #[test]
    fn a_vocabulary_without_the_start_or_end_token_is_refused() {
        let no_end = br#"{"<|startoftext|>": 0, "a</w>": 1}"#;
        assert!(matches!(Tokenizer::from_json_and_merges(no_end, "", 8), Err(TokenizerError::MissingSpecialToken("<|endoftext|>"))));
        let no_start = br#"{"<|endoftext|>": 0, "a</w>": 1}"#;
        assert!(matches!(Tokenizer::from_json_and_merges(no_start, "", 8), Err(TokenizerError::MissingSpecialToken("<|startoftext|>"))));
    }

    /// A word of more than 256 bytes is not merged but loses nothing: the old rule kept its first 256 bytes only.
    #[test]
    fn a_very_long_word_keeps_every_byte() {
        let vocab = br#"{"<|startoftext|>": 1, "<|endoftext|>": 2, "a": 3, "a</w>": 4, "aa": 5}"#;
        let tok = Tokenizer::from_json_and_merges(vocab, "a a\n", 1000).unwrap();
        // at the limit the pairs merge (255 a's and a final a</w>: 127 pairs, then a, a</w>)...
        let at = tok.encode(&"a".repeat(MAX_WORD_SYMBOLS));
        assert_eq!(at.eos_index, 1 + 127 + 1 + 1);
        // ...one past it they don't: a single token for each byte, the last one ending the word
        let past = tok.encode(&"a".repeat(MAX_WORD_SYMBOLS + 1));
        assert_eq!(past.eos_index, 1 + MAX_WORD_SYMBOLS + 1);
        assert_eq!(past.ids[MAX_WORD_SYMBOLS], 3);
        assert_eq!(past.ids[MAX_WORD_SYMBOLS + 1], 4, "the last byte carries the end-of-word marker");
        assert_eq!(past.ids[MAX_WORD_SYMBOLS + 2], 2);
        assert!(!past.truncated);
    }

    #[test]
    fn symbols_merge_by_rank_up_to_the_word_limit() {
        let ranks = parse_merges("#version: 0.2\nb c\na b\n").unwrap();
        let v = |s: &[&str]| s.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        assert_eq!(merge_symbols(&ranks, v(&["a", "b", "c"])), v(&["a", "bc"]), "b c ranks first");
        assert_eq!(merge_symbols(&ranks, v(&["a", "b"])), v(&["ab"]));
        assert_eq!(merge_symbols(&ranks, Vec::new()), Vec::<String>::new());
        let ranks = parse_merges("a a\n").unwrap();
        assert_eq!(merge_symbols(&ranks, vec!["a".to_string(); MAX_WORD_SYMBOLS]).len(), MAX_WORD_SYMBOLS / 2, "at the limit");
        assert_eq!(merge_symbols(&ranks, vec!["a".to_string(); MAX_WORD_SYMBOLS + 1]).len(), MAX_WORD_SYMBOLS + 1, "one over: as they are");
    }

    #[test]
    fn merge_rules_are_read_leniently_but_exactly_two_to_a_line() {
        let ranks = parse_merges("#version: 0.2\n\n a b \n\tc\td\r\na b\n").unwrap();
        assert_eq!(ranks.get(&("a".into(), "b".into())), Some(&0), "a pair listed twice keeps its first rank");
        assert_eq!(ranks.get(&("c".into(), "d".into())), Some(&1));
        assert_eq!(ranks.len(), 2);
        for (text, line) in [("a\n", 1), ("#version: 0.2\na b\nc d e\n", 3), ("\na\n", 2)] {
            assert!(matches!(parse_merges(text), Err(TokenizerError::InvalidMerge { line: l, .. }) if l == line), "{text:?}");
        }
        assert!(parse_merges("").unwrap().is_empty());
    }

    #[test]
    fn merges_that_are_not_text_say_which_file() {
        let dir = lcc_testkit::TempDir::new("ml-merges-utf8");
        std::fs::write(dir.join("vocab.json"), br#"{"<|startoftext|>": 0, "<|endoftext|>": 1}"#).unwrap();
        std::fs::write(dir.join("merges.txt"), [b'a', b' ', 0xFF, 0xFE, b'\n']).unwrap();
        match Tokenizer::load(&dir) {
            Err(TokenizerError::Io { path, message }) => {
                assert!(path.ends_with("merges.txt") && message.to_lowercase().contains("utf-8"), "{path}: {message}")
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rejects_invalid_tokenizer_files() {
        assert!(Tokenizer::from_json_and_merges(b"{}", "", 8).is_err());
        let bad_merges = "a\n";
        let vocab = br#"{"<|startoftext|>": 0, "<|endoftext|>": 1}"#;
        assert!(Tokenizer::from_json_and_merges(vocab, bad_merges, 8).is_err());
    }
}

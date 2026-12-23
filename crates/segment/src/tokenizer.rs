//! Modified work (Apache License 2.0, §4(b)): ported by the project contributors in 2026 from
//! the Python/PyTorch SAM 3 code of Hugging Face Transformers (the CLIP tokenizer used by `models/sam3`), Copyright The HuggingFace

use std::collections::HashMap;
use std::path::Path;

use crate::{Error, Result};

pub const CONTEXT: usize = 32;
const BOS: u32 = 49406;

pub const EOS: u32 = 49407;

/// Rows of the CLIP token-embedding tables the consumers (SAM 3 text encoder, OWLv2) are built for: every id in a
/// loaded vocabulary must be below this, or the embedding gather would index past its table.
pub const VOCAB_SIZE: u32 = 49408;

/// Largest `vocab.json` / `merges.txt` accepted (the real files are about 1.0 MB and 0.5 MB).
const MAX_FILE_BYTES: u64 = 16 << 20;

/// Longest prompt, in bytes, that is tokenized; more is cut (and reported through [`Encoded::truncated`]). The model
/// reads at most `CONTEXT` tokens, so this is far above anything that can matter.
pub const MAX_QUERY_BYTES: usize = 8 * 1024;

/// Most byte symbols of one word that go through the BPE merge loop (its cost grows with the square of the length).
const MAX_WORD_SYMBOLS: usize = 256;

pub struct Tokenizer {
    vocab: HashMap<String, u32>,
    ranks: HashMap<(String, String), usize>,
    byte_char: [char; 256],
}

/// One encoded prompt: `ids` and `valid` are `context` long.
pub struct Encoded {
    pub ids: Vec<u32>,
    pub valid: Vec<bool>,
    /// The prompt did not fit: text past `MAX_QUERY_BYTES`, a word past `MAX_WORD_SYMBOLS` bytes, or more tokens than
    /// fit in the context were left out.
    pub truncated: bool,
}

fn bytes_to_unicode() -> [char; 256] {
    let mut map = ['\0'; 256];
    let mut n = 0u32;
    for b in 0..=255u8 {
        let printable = (b'!'..=b'~').contains(&b) || (0xA1..=0xAC).contains(&b) || (0xAE..=0xFF).contains(&b);
        let c = if printable {
            u32::from(b)
        } else {
            n += 1;
            255 + n
        };
        if let Some(slot) = map.get_mut(usize::from(b)) {
            *slot = char::from_u32(c).unwrap_or('?');
        }
    }
    map
}

/// `text` cut to at most `max` bytes at a char boundary; whether it was cut.
fn clip_bytes(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text.get(..end).unwrap_or_default(), true)
}

impl Tokenizer {
    /// Reads `vocab.json` and `merges.txt` from `dir` and checks they are the CLIP vocabulary the models were
    /// trained with (the special tokens at their ids, every id inside the embedding table, every byte symbol present).
    pub fn load(dir: &Path) -> Result<Self> {
        let read = |name: &str| -> Result<String> {
            let bytes = crate::plain_file::read_capped(&dir.join(name), MAX_FILE_BYTES)?;
            String::from_utf8(bytes).map_err(|e| Error::Model(format!("{name}: not UTF-8 text ({e})")))
        };
        let vocab: HashMap<String, u32> = serde_json::from_str(&read("vocab.json")?).map_err(|e| Error::Model(format!("vocab.json: {e}")))?;
        let merges = read("merges.txt")?;
        let t = Self::new(vocab, &merges)?;
        t.check_clip_vocab()?;
        Ok(t)
    }

    /// A tokenizer over `vocab` and the rules of `merges` (`merges.txt` text: an optional `#version` line, then one
    /// `left right` pair per line, best first). A line that is not exactly two symbols is an error; a pair listed
    /// twice keeps its first (best) rank.
    pub fn new(vocab: HashMap<String, u32>, merges: &str) -> Result<Self> {
        let mut ranks = HashMap::new();
        let mut rank = 0usize;
        for (i, raw) in merges.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with("#version") {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) else {
                return Err(Error::Model(format!("merges.txt line {}: expected two symbols separated by a space", i + 1)));
            };
            ranks.entry((a.to_string(), b.to_string())).or_insert(rank);
            rank += 1;
        }
        Ok(Self { vocab, ranks, byte_char: bytes_to_unicode() })
    }

    fn check_clip_vocab(&self) -> Result<()> {
        for (name, id) in [("<|startoftext|>", BOS), ("<|endoftext|>", EOS)] {
            if self.vocab.get(name) != Some(&id) {
                return Err(Error::Model(format!("vocab.json: `{name}` must be token {id} (is this the CLIP vocabulary?)")));
            }
        }
        if let Some((piece, id)) = self.vocab.iter().find(|(_, id)| **id >= VOCAB_SIZE) {
            return Err(Error::Model(format!("vocab.json: `{piece}` is token {id}, past the {VOCAB_SIZE} rows of the embedding table")));
        }
        for c in self.byte_char {
            for piece in [c.to_string(), format!("{c}</w>")] {
                if !self.vocab.contains_key(&piece) {
                    return Err(Error::Model(format!("vocab.json: the byte symbol `{piece}` is missing (is this the CLIP vocabulary?)")));
                }
            }
        }
        Ok(())
    }

    pub fn encode(&self, text: &str) -> (Vec<u32>, Vec<bool>) {
        self.encode_padded(text, CONTEXT, EOS)
    }

    pub fn encode_padded(&self, text: &str, context: usize, pad: u32) -> (Vec<u32>, Vec<bool>) {
        let e = self.encode_checked(text, context, pad);
        (e.ids, e.valid)
    }

    /// `text` as `context` ids (BOS, the pieces, EOS, then `pad`) and which of them are real. Work stops once the
    /// context is full, so a long prompt costs no more than one that just fits.
    pub fn encode_checked(&self, text: &str, context: usize, pad: u32) -> Encoded {
        let context = context.max(2);
        let limit = context - 1;
        let (text, mut truncated) = clip_bytes(text, MAX_QUERY_BYTES);
        let mut ids = vec![BOS];
        'words: for word in pre_tokenize(&text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()) {
            if ids.len() >= limit {
                truncated = true;
                break;
            }
            truncated |= word.len() > MAX_WORD_SYMBOLS;
            let mapped: String = word.bytes().take(MAX_WORD_SYMBOLS).map(|b| self.byte_char.get(usize::from(b)).copied().unwrap_or('?')).collect();
            for piece in self.bpe(&mapped) {
                if ids.len() >= limit {
                    truncated = true;
                    break 'words;
                }
                ids.push(self.vocab.get(&piece).copied().unwrap_or(EOS));
            }
        }
        ids.push(EOS);
        let n = ids.len();
        ids.resize(context, pad);
        let valid = (0..context).map(|i| i < n).collect();
        Encoded { ids, valid, truncated }
    }

    fn bpe(&self, word: &str) -> Vec<String> {
        let mut syms: Vec<String> = word.chars().map(String::from).collect();
        if let Some(last) = syms.last_mut() {
            last.push_str("</w>");
        }
        loop {
            let best = syms
                .windows(2)
                .enumerate()
                .filter_map(|(i, w)| match w {
                    [a, b] => self.ranks.get(&(a.clone(), b.clone())).map(|r| (*r, i)),
                    _ => None,
                })
                .min();
            let Some((_, i)) = best else { break };
            let (Some(a), Some(b)) = (syms.get(i).cloned(), syms.get(i + 1).cloned()) else { break };
            let merged = a.clone() + &b;

            let mut out = Vec::with_capacity(syms.len());
            let mut j = 0;
            while j < syms.len() {
                if j + 1 < syms.len() && syms.get(j) == Some(&a) && syms.get(j + 1) == Some(&b) {
                    out.push(merged.clone());
                    j += 2;
                } else {
                    out.extend(syms.get(j).cloned());
                    j += 1;
                }
            }
            syms = out;
            if syms.len() == 1 {
                break;
            }
        }
        syms
    }
}

fn pre_tokenize(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '\'' {
            let rest: String = chars.get(i + 1..(i + 3).min(chars.len())).map(|s| s.iter().collect()).unwrap_or_default();
            if let Some(k) = ["re", "ve", "ll"]
                .iter()
                .find(|k| rest.starts_with(**k))
                .map(|k| k.len())
                .or_else(|| rest.chars().next().filter(|c| matches!(c, 's' | 't' | 'm' | 'd')).map(|_| 1))
            {
                out.push(chars.get(i..i + 1 + k).map(|s| s.iter().collect()).unwrap_or_default());
                i += 1 + k;
                continue;
            }
        }
        let start = i;
        if c.is_alphabetic() {
            while chars.get(i).is_some_and(|c| c.is_alphabetic()) {
                i += 1;
            }
        } else if c.is_numeric() {
            i += 1;
        } else {
            while chars.get(i).is_some_and(|c| !c.is_whitespace() && !c.is_alphabetic() && !c.is_numeric()) {
                i += 1;
            }
        }
        out.push(chars.get(start..i).map(|s| s.iter().collect()).unwrap_or_default());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_clip() {
        assert_eq!(pre_tokenize("a dog's toy, 25 cats!"), ["a", "dog", "'s", "toy", ",", "2", "5", "cats", "!"]);
    }

    fn toy(words: &[(&str, u32)], merges: &str) -> Tokenizer {
        let vocab: HashMap<String, u32> = words.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        Tokenizer::new(vocab, merges).unwrap()
    }

    #[test]
    fn merges_by_rank() {
        let t = toy(&[("c", 1), ("a", 2), ("t</w>", 3), ("ca", 4), ("cat</w>", 5)], "#version: 0.2\nc a\nca t</w>\n");
        let (ids, valid) = t.encode("  CAT ");
        assert_eq!(&ids[..3], &[BOS, 5, EOS]);
        assert_eq!(ids.len(), CONTEXT);
        assert_eq!(valid.iter().filter(|v| **v).count(), 3);

        let (ids, valid) = t.encode_padded("cat", 16, 0);
        assert_eq!((&ids[..4], ids.len()), (&[BOS, 5, EOS, 0][..], 16));
        assert_eq!(valid.iter().filter(|v| **v).count(), 3);
        let (ids, _) = t.encode_padded(&"cat ".repeat(40), 16, 0);
        assert_eq!((ids.len(), ids.last()), (16, Some(&EOS)));
        assert_eq!(t.encode_padded("", 0, 0).0, vec![BOS, EOS]);
    }

    #[test]
    fn a_prompt_that_fills_the_context_exactly_is_not_truncated_one_more_token_is() {
        let t = toy(&[("a</w>", 1), ("b</w>", 2), ("c</w>", 3)], "");
        // BOS + 3 pieces + EOS = 5 = the context
        let e = t.encode_checked("a b c", 5, 0);
        assert_eq!((e.ids.as_slice(), e.truncated), (&[BOS, 1, 2, 3, EOS][..], false));
        // one slot less: the last piece is left out
        let e = t.encode_checked("a b c", 4, 0);
        assert_eq!((e.ids.as_slice(), e.truncated), (&[BOS, 1, 2, EOS][..], true));
        // one slot more: padded, not truncated
        let e = t.encode_checked("a b c", 6, 0);
        assert_eq!((e.ids.as_slice(), e.truncated), (&[BOS, 1, 2, 3, EOS, 0][..], false));
        // the old entry points give the same ids
        assert_eq!(t.encode_padded("a b c", 4, 0).0, [BOS, 1, 2, EOS]);
        assert!(!t.encode_checked("", 5, 0).truncated);
    }

    #[test]
    fn a_word_is_cut_at_the_symbol_cap_and_the_text_at_the_byte_cap() {
        let t = toy(&[("a", 1), ("a</w>", 2)], "");
        let room = 2 * MAX_WORD_SYMBOLS;
        let at = t.encode_checked(&"a".repeat(MAX_WORD_SYMBOLS), room, 0);
        assert!(!at.truncated);
        assert_eq!(at.valid.iter().filter(|v| **v).count(), MAX_WORD_SYMBOLS + 2);
        let over = t.encode_checked(&"a".repeat(MAX_WORD_SYMBOLS + 1), room, 0);
        assert!(over.truncated);
        assert_eq!(over.valid.iter().filter(|v| **v).count(), MAX_WORD_SYMBOLS + 2, "the 257th letter is not tokenized");

        assert_eq!(clip_bytes("abc", 3), ("abc", false));
        assert_eq!(clip_bytes("abc", 2), ("ab", true));
        assert_eq!(clip_bytes("abc", 4), ("abc", false));
        // a cut never splits a character: 'é' is two bytes
        assert_eq!(clip_bytes("aé", 2), ("a", true));
        assert_eq!(clip_bytes("aé", 3), ("aé", false));
        assert_eq!(clip_bytes("é", 0), ("", true));
    }

    #[test]
    fn a_huge_prompt_is_bounded_and_flagged() {
        // a merge chain that takes one pass per symbol of the word: quadratic if the word were not capped
        let mut vocab = vec![("a".to_string(), 1u32), ("a</w>".to_string(), 2)];
        let mut merges = String::from("#version: 0.2\n");
        for k in 1..MAX_WORD_SYMBOLS {
            merges.push_str(&format!("a {}</w>\n", "a".repeat(k)));
            vocab.push((format!("{}</w>", "a".repeat(k + 1)), u32::try_from(k + 2).unwrap()));
        }
        let t = Tokenizer::new(vocab.into_iter().collect(), &merges).unwrap();
        for len in [10 * MAX_QUERY_BYTES, 10_000_000] {
            let e = t.encode_checked(&"a".repeat(len), CONTEXT, 0);
            // the whole word collapses to one piece; the text past the byte cap is cut, which is reported
            assert!(e.truncated, "{len}");
            assert_eq!(e.ids.len(), CONTEXT);
        }
        // other hostile text: no panic, still `context` long
        let emoji = "\u{1F600}".repeat(100_000);
        for text in ["\u{0}\u{0}", emoji.as_str(), "'s'll'", "e\u{301}e\u{301}", "\u{FFFF}"] {
            let e = t.encode_checked(text, CONTEXT, 0);
            assert_eq!((e.ids.len(), e.valid.len()), (CONTEXT, CONTEXT));
            assert_eq!(e.ids.get(e.valid.iter().filter(|v| **v).count() - 1), Some(&EOS));
        }
    }

    #[test]
    fn merge_lines_must_be_pairs_and_the_first_of_a_repeated_pair_wins() {
        let words = [("a", 1), ("b", 2), ("c</w>", 3), ("ab", 4), ("bc</w>", 5), ("a</w>", 6), ("b</w>", 7)];
        for (k, bad) in ["a\n", "a b c\n", "a\tb\tc\n", "x y\nzzz\n"].into_iter().enumerate() {
            let err = Tokenizer::new(HashMap::new(), bad).err().map(|e| e.to_string()).unwrap_or_default();
            assert!(err.contains("merges.txt line"), "{k}: {err}");
        }
        assert!(Tokenizer::new(HashMap::new(), "\n  \n#version: 0.2\n\r\n").is_ok());
        let err = Tokenizer::new(HashMap::new(), "a b\nc\n").err().unwrap().to_string();
        assert!(err.contains("line 2"), "{err}");

        // `b c</w>` listed first and again after `a b`: its first rank (0) beats `a b` (1), so the result is a + bc
        let t = toy(&words, "b c</w>\na b\nb c</w>\n");
        assert_eq!(t.encode_padded("abc", 8, 0).0[..4], [BOS, 1, 5, EOS]);
    }

    #[test]
    fn a_piece_missing_from_the_vocab_is_the_end_token_as_in_the_reference() {
        let t = toy(&[("a</w>", 1)], "");
        assert_eq!(t.encode_padded("a z", 8, 0).0[..4], [BOS, 1, EOS, EOS]);
    }

    /// The smallest vocabulary `load` accepts: the 256 byte symbols (plain and word-final) and the two specials.
    fn clip_files(name: &str, edit: impl FnOnce(&mut HashMap<String, u32>)) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lc-tok-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut vocab: HashMap<String, u32> = HashMap::new();
        for (i, c) in bytes_to_unicode().into_iter().enumerate() {
            vocab.insert(c.to_string(), u32::try_from(i).unwrap());
            vocab.insert(format!("{c}</w>"), u32::try_from(256 + i).unwrap());
        }
        vocab.insert("<|startoftext|>".into(), BOS);
        vocab.insert("<|endoftext|>".into(), EOS);
        edit(&mut vocab);
        std::fs::write(dir.join("vocab.json"), serde_json::to_string(&vocab).unwrap()).unwrap();
        std::fs::write(dir.join("merges.txt"), "#version: 0.2\n").unwrap();
        dir
    }

    fn load_err(dir: &Path) -> String {
        Tokenizer::load(dir).err().map(|e| e.to_string()).unwrap_or_default()
    }

    #[test]
    fn load_checks_the_vocabulary_is_the_clip_one() {
        let ok = clip_files("ok", |_| {});
        let t = Tokenizer::load(&ok).unwrap();
        let (ids, valid) = t.encode("hi");
        assert_eq!((ids[0], valid.iter().filter(|v| **v).count()), (BOS, 4));
        assert_eq!(ids.len(), CONTEXT);

        let swapped = clip_files("swapped", |v| {
            v.insert("<|startoftext|>".into(), 5);
        });
        assert!(load_err(&swapped).contains("must be token 49406"), "{}", load_err(&swapped));
        let nospecial = clip_files("nospecial", |v| {
            v.remove("<|endoftext|>");
        });
        assert!(load_err(&nospecial).contains("must be token 49407"), "{}", load_err(&nospecial));
        // the last row of the embedding table is fine, the next one is past it
        let last = clip_files("last", |v| {
            v.insert("zz".into(), VOCAB_SIZE - 1);
        });
        assert!(Tokenizer::load(&last).is_ok());
        let past = clip_files("past", |v| {
            v.insert("zz".into(), VOCAB_SIZE);
        });
        assert!(load_err(&past).contains("past the 49408 rows"), "{}", load_err(&past));
        let nobyte = clip_files("nobyte", |v| {
            v.remove("a</w>");
        });
        assert!(load_err(&nobyte).contains("byte symbol `a</w>`"), "{}", load_err(&nobyte));

        for d in [ok, swapped, nospecial, last, past, nobyte] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn load_reports_unusable_files() {
        let d = clip_files("files", |_| {});
        std::fs::write(d.join("merges.txt"), "a b\nnot-a-pair\n").unwrap();
        assert!(load_err(&d).contains("merges.txt line 2"), "{}", load_err(&d));
        std::fs::write(d.join("merges.txt"), [0xffu8, 0xfe]).unwrap();
        assert!(load_err(&d).contains("merges.txt: not UTF-8"), "{}", load_err(&d));
        std::fs::write(d.join("vocab.json"), "{").unwrap();
        assert!(load_err(&d).contains("vocab.json"), "{}", load_err(&d));

        // a file over the cap is refused without being read
        let big = std::fs::File::create(d.join("vocab.json")).unwrap();
        big.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert!(load_err(&d).contains("byte limit"), "{}", load_err(&d));
        big.set_len(MAX_FILE_BYTES).unwrap();
        assert!(!load_err(&d).contains("byte limit"));

        // a folder where a file belongs, and a missing file
        std::fs::remove_file(d.join("vocab.json")).unwrap();
        std::fs::create_dir(d.join("vocab.json")).unwrap();
        assert!(load_err(&d).contains("not a regular file"), "{}", load_err(&d));
        assert!(load_err(&d.join("nowhere")).contains("vocab.json"));
        let _ = std::fs::remove_dir_all(d);
    }
}

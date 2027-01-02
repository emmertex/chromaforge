//! The text encoder's tokenizer: byte-level BPE as Qwen2/Qwen3 use it, read from the model's `tokenizer.json`
//! (Hugging Face `tokenizers` format). Written from the format's description and checked against the `tokenizers`
//! library on a small tokenizer of the same configuration (`tests`).
//!
//! Encoding a text: the added tokens (`<|im_start|>`, `<think>`…) are cut out first and map to their own ids; the rest
//! is NFC-normalized, split by Qwen2's pre-tokenizer pattern ([`split`]), each piece's UTF-8 bytes are mapped to
//! printable characters (GPT-2's byte table) and merged by rank.

use std::collections::HashMap;

/// Most bytes of `tokenizer.json` read (Qwen3's is 11 MB).
pub const MAX_FILE: u64 = 64 * 1024 * 1024;
/// Most characters of text encoded (longer text is refused, not cut).
pub const MAX_TEXT: usize = 16 * 1024;
/// Most byte symbols one piece may have and still be merged (bounds the work: merging is quadratic). A longer piece is
/// not merged, so no byte of it is lost. Higher than any prompt the app takes, whose words can be long: CJK text has
/// no spaces to cut at.
pub const MAX_WORD_SYMBOLS: usize = 4096;
/// The tokens the chat template is made of.
pub const TEMPLATE_TOKENS: [&str; 5] = ["<|im_start|>", "<|im_end|>", "<think>", "</think>", "<|endoftext|>"];
/// The pattern [`split`] is written out from.
pub const SPLIT_PATTERN: &str = r"(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+";

const DAMAGED_VOCAB: &str = "the tokenizer's vocabulary has an entry the app can't read";
const DAMAGED_ADDED: &str = "the tokenizer has an added token the app can't read";

#[derive(Debug)]
pub struct Tokenizer {
    vocab: HashMap<String, u32>,
    /// `(left, right)` → rank (lower merges first).
    merges: HashMap<(String, String), u32>,
    /// Added tokens, longest first: `(content, id)`.
    added: Vec<(String, u32)>,
    ignore_merges: bool,
    /// Byte → the character standing for it.
    bytes: [char; 256],
}

impl Tokenizer {
    /// Read `tokenizer.json`'s text. Only a tokenizer of the kind [`Tokenizer::encode`] does is taken: byte-level BPE with
    /// Qwen2's normalizer and pre-tokenizer, and the chat template's tokens.
    pub fn from_json(text: &str) -> Result<Tokenizer, String> {
        let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("the tokenizer file is damaged: {e}"))?;
        let model = v.get("model").ok_or("the tokenizer file has no model")?;
        if model.get("type").and_then(|t| t.as_str()) != Some("BPE") {
            return Err("the tokenizer is not a BPE tokenizer".into());
        }
        check_text_steps(&v)?;
        let vocab: HashMap<String, u32> = model
            .get("vocab")
            .and_then(|v| v.as_object())
            .ok_or("the tokenizer has no vocabulary")?
            .iter()
            .map(|(k, id)| Ok((k.clone(), token_id(id).ok_or(DAMAGED_VOCAB)?)))
            .collect::<Result<_, String>>()?;
        if vocab.is_empty() {
            return Err("the tokenizer's vocabulary is empty".into());
        }
        let mut merges = HashMap::new();
        for (rank, m) in model.get("merges").and_then(|m| m.as_array()).ok_or("the tokenizer has no merges")?.iter().enumerate() {
            // "a b" (older files) or ["a", "b"]
            let pair = match m {
                serde_json::Value::String(s) => s.split_once(' ').map(|(a, b)| (a.to_string(), b.to_string())),
                serde_json::Value::Array(a) => match (a.first().and_then(|x| x.as_str()), a.get(1).and_then(|x| x.as_str())) {
                    (Some(l), Some(r)) => Some((l.to_string(), r.to_string())),
                    _ => None,
                },
                _ => None,
            };
            let (pair, rank) = (pair.ok_or("a merge the tokenizer can't read")?, u32::try_from(rank).map_err(|_| "too many merges")?);
            merges.entry(pair).or_insert(rank);
        }
        let mut added = v
            .get("added_tokens")
            .and_then(|a| a.as_array())
            .ok_or("the tokenizer has no added tokens")?
            .iter()
            .map(|t| {
                let content = t.get("content").and_then(|c| c.as_str()).filter(|c| !c.is_empty()).ok_or(DAMAGED_ADDED)?;
                Ok((content.to_string(), t.get("id").and_then(token_id).ok_or(DAMAGED_ADDED)?))
            })
            .collect::<Result<Vec<(String, u32)>, String>>()?;
        for name in TEMPLATE_TOKENS {
            if !added.iter().any(|(c, _)| c == name) {
                return Err(format!("the tokenizer has no {name} token"));
            }
        }
        added.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(&b.0)));
        let ignore_merges = model.get("ignore_merges").and_then(|b| b.as_bool()).unwrap_or(false);
        Ok(Tokenizer { vocab, merges, added, ignore_merges, bytes: byte_chars() })
    }

    /// The id of an added token (`<|endoftext|>`).
    pub fn added_id(&self, content: &str) -> Option<u32> {
        self.added.iter().find(|(c, _)| c == content).map(|(_, id)| *id)
    }

    /// The token ids of `text`.
    pub fn encode(&self, text: &str) -> Result<Vec<u32>, String> {
        if text.chars().count() > MAX_TEXT {
            return Err("the text is too long to encode".into());
        }
        let mut out = Vec::new();
        let mut rest = text;
        while !rest.is_empty() {
            // the next added token, earliest first (longest at the same place)
            let next = self
                .added
                .iter()
                .filter_map(|(c, id)| rest.find(c.as_str()).map(|at| (at, c.len(), *id)))
                .min_by_key(|&(at, len, _)| (at, std::cmp::Reverse(len)));
            let (plain, after) = match next {
                Some((at, len, id)) => {
                    let plain = rest.get(..at).unwrap_or_default();
                    self.encode_plain(plain, &mut out)?;
                    out.push(id);
                    (None, rest.get(at + len..).unwrap_or_default())
                }
                None => (Some(rest), ""),
            };
            if let Some(p) = plain {
                self.encode_plain(p, &mut out)?;
            }
            rest = after;
        }
        Ok(out)
    }

    fn encode_plain(&self, text: &str, out: &mut Vec<u32>) -> Result<(), String> {
        use unicode_normalization::UnicodeNormalization;
        if text.is_empty() {
            return Ok(());
        }
        let text: String = text.nfc().collect();
        for piece in split(&text) {
            let mapped: String = piece.bytes().map(|b| self.bytes.get(usize::from(b)).copied().unwrap_or('?')).collect();
            if self.ignore_merges
                && let Some(&id) = self.vocab.get(&mapped)
            {
                out.push(id);
                continue;
            }
            for sym in self.bpe(&mapped) {
                out.push(*self.vocab.get(&sym).ok_or_else(|| format!("the tokenizer has no token for {sym:?}"))?);
            }
        }
        Ok(())
    }

    /// Merge `word`'s characters by rank until no pair merges.
    fn bpe(&self, word: &str) -> Vec<String> {
        let mut syms: Vec<String> = word.chars().map(String::from).collect();
        if syms.len() > MAX_WORD_SYMBOLS {
            return syms;
        }
        loop {
            let best = syms
                .windows(2)
                .enumerate()
                .filter_map(|(i, w)| match w {
                    [a, b] => self.merges.get(&(a.clone(), b.clone())).map(|r| (*r, i)),
                    _ => None,
                })
                .min();
            let Some((rank, _)) = best else { return syms };
            // merge every occurrence of that pair, left to right
            let mut merged = Vec::with_capacity(syms.len());
            let mut i = 0;
            while i < syms.len() {
                match (syms.get(i), syms.get(i + 1)) {
                    (Some(a), Some(b)) if self.merges.get(&(a.clone(), b.clone())) == Some(&rank) => {
                        merged.push(format!("{a}{b}"));
                        i += 2;
                    }
                    (Some(a), _) => {
                        merged.push(a.clone());
                        i += 1;
                    }
                    _ => break,
                }
            }
            syms = merged;
        }
    }
}

fn token_id(v: &serde_json::Value) -> Option<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok())
}

/// The file's normalizer and pre-tokenizer have to be the ones [`Tokenizer::encode`] does: others would give other
/// ids for the same text, which the model would read as other words.
fn check_text_steps(v: &serde_json::Value) -> Result<(), String> {
    let text = |v: &serde_json::Value, key: &str| v.get(key).and_then(|x| x.as_str()).map(str::to_string);
    if v.get("normalizer").and_then(|n| text(n, "type")).as_deref() != Some("NFC") {
        return Err("the tokenizer doesn't normalize text as this app does (NFC)".into());
    }
    let pre = v.get("pre_tokenizer");
    let steps = pre.filter(|p| text(p, "type").as_deref() == Some("Sequence")).and_then(|p| p.get("pretokenizers")).and_then(|s| s.as_array());
    let qwen = matches!(steps.map(Vec::as_slice), Some([split, bytes])
        if text(split, "type").as_deref() == Some("Split")
            && split.get("pattern").and_then(|p| text(p, "Regex")).as_deref() == Some(SPLIT_PATTERN)
            && text(split, "behavior").as_deref() == Some("Isolated")
            && split.get("invert") == Some(&serde_json::Value::Bool(false))
            && text(bytes, "type").as_deref() == Some("ByteLevel")
            // (both are on when the file leaves them out, and change the ids)
            && bytes.get("add_prefix_space") == Some(&serde_json::Value::Bool(false))
            && bytes.get("use_regex") == Some(&serde_json::Value::Bool(false)));
    if !qwen {
        return Err("the tokenizer doesn't split text as this app does (Qwen2's way)".into());
    }
    Ok(())
}

/// GPT-2's table of a printable character for every byte.
pub(crate) fn byte_chars() -> [char; 256] {
    let mut table = ['\0'; 256];
    let mut extra = 0u32;
    for b in 0..=255u8 {
        let printable = matches!(b, b'!'..=b'~' | 0xA1..=0xAC | 0xAE..=0xFF);
        let c = if printable {
            char::from(b)
        } else {
            let c = char::from_u32(256 + extra).unwrap_or('?');
            extra += 1;
            c
        };
        if let Some(slot) = table.get_mut(usize::from(b)) {
            *slot = c;
        }
    }
    table
}

fn is_letter(c: char) -> bool {
    use std::sync::OnceLock;
    static L: OnceLock<Option<regex::Regex>> = OnceLock::new();
    if c.is_ascii() {
        return c.is_ascii_alphabetic();
    }
    let mut buf = [0u8; 4];
    L.get_or_init(|| regex::Regex::new(r"^\p{L}$").ok()).as_ref().is_some_and(|r| r.is_match(c.encode_utf8(&mut buf)))
}

fn is_number(c: char) -> bool {
    // \p{N} is Nd, Nl and No: what `char::is_numeric` tests
    c.is_numeric()
}

fn is_newline(c: char) -> bool {
    c == '\r' || c == '\n'
}

/// Qwen2's pre-tokenizer: the pieces the pattern
/// `(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+`
/// cuts `text` into (written out by hand: the pattern looks ahead, which the `regex` crate can't).
pub fn split(text: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let at = |i: usize| chars.get(i).map(|&(_, c)| c);
    let byte = |i: usize| chars.get(i).map_or(text.len(), |&(b, _)| b);
    let run = |mut i: usize, f: &dyn Fn(char) -> bool| {
        while at(i).is_some_and(f) {
            i += 1;
        }
        i
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let Some(c) = at(i) else { break };
        let end = 'm: {
            // contractions
            if c == '\'' {
                let lower = |k: usize| at(i + k).map(|c| c.to_ascii_lowercase());
                for suffix in ["s", "t", "re", "ve", "m", "ll", "d"] {
                    if suffix.chars().enumerate().all(|(k, s)| lower(k + 1) == Some(s)) {
                        break 'm i + 1 + suffix.len();
                    }
                }
            }
            // [^\r\n\p{L}\p{N}]?\p{L}+
            if is_letter(c) {
                break 'm run(i, &is_letter);
            }
            if !is_newline(c) && !is_number(c) && at(i + 1).is_some_and(is_letter) {
                break 'm run(i + 1, &is_letter);
            }
            // \p{N}
            if is_number(c) {
                break 'm i + 1;
            }
            //  ?[^\s\p{L}\p{N}]+[\r\n]*
            let punct = |c: char| !c.is_whitespace() && !is_letter(c) && !is_number(c);
            let start = if c == ' ' && at(i + 1).is_some_and(punct) { i + 1 } else { i };
            if at(start).is_some_and(punct) {
                let e = run(start, &punct);
                break 'm run(e, &is_newline);
            }
            if c.is_whitespace() {
                let e = run(i, &char::is_whitespace);
                // \s*[\r\n]+: up to the last line break of the run
                if let Some(last) = (i..e).rev().find(|&k| at(k).is_some_and(is_newline)) {
                    break 'm last + 1;
                }
                // \s+(?!\S): all of a run at the end, else all but its last
                if e == chars.len() || e - i == 1 {
                    break 'm e;
                }
                break 'm e - 1;
            }
            i + 1
        };
        let end = end.max(i + 1);
        out.push(text.get(byte(i)..byte(end)).unwrap_or_default());
        i = end;
    }
    out
}

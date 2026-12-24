//! The two CLIP byte-level BPE tokenizers (`lcc_ml::tokenizer` for search and keywords, `lcc_segment::tokenizer` for
//! SAM 3 and OWLv2) read the same vocabulary and merges, so they must give the same ids for the same text. They cannot
//! share code (that needs a new crate edge, an open design question), so this test is what ties them together: both are
//! built over one synthetic vocabulary and every input of a table goes through both.
//!
//! The deliberate differences, each pinned below: a piece the vocabulary lacks (the end token in `lcc_segment`, left out
//! in `lcc_ml`) and the smallest context (2 against 4). The special tokens' ids are the real CLIP ones here, which is
//! what `lcc_segment` fixes and `lcc_ml` reads from the vocabulary.
#![cfg(feature = "sam")]

use std::collections::HashMap;

use lcc_ml::tokenizer::Tokenizer as Ml;
use lcc_segment::tokenizer::{EOS, MAX_QUERY_BYTES, Tokenizer as Segment, VOCAB_SIZE};

const BOS: u32 = 49406;

/// The GPT-2 / CLIP printable byte table: a byte that prints stands for itself, the rest move above U+00FF in order.
fn byte_table() -> [char; 256] {
    let mut table = ['\0'; 256];
    let mut extra = 0u32;
    for (b, slot) in (0u32..256).zip(table.iter_mut()) {
        let direct = (0x21..=0x7E).contains(&b) || (0xA1..=0xAC).contains(&b) || (0xAE..=0xFF).contains(&b);
        let c = if direct {
            b
        } else {
            extra += 1;
            255 + extra
        };
        *slot = char::from_u32(c).unwrap();
    }
    table
}

/// The merges, best first, as the symbols the byte table gives (the UTF-8 bytes of "é" are 0xC3 0xA9, the symbols
/// `Ã` and `©`).
const MERGES: &[(&str, &str)] = &[
    ("t", "h"),
    ("th", "e</w>"),
    ("c", "a"),
    ("ca", "t</w>"),
    ("s", "u"),
    ("su", "n</w>"),
    ("a", "a"),
    ("d", "o"),
    ("do", "g</w>"),
    ("\u{c3}", "\u{a9}"),
    ("\u{c3}\u{a9}", "c"),
    ("o", "l</w>"),
];

/// A vocabulary with every byte symbol (plain and word-final), every merge result and the two special tokens at the ids
/// the real CLIP vocabulary gives them; and the merges text.
fn vocab_and_merges() -> (HashMap<String, u32>, String) {
    let mut vocab = HashMap::new();
    for (id, c) in (0u32..).zip(byte_table()) {
        vocab.insert(c.to_string(), id);
        vocab.insert(format!("{c}</w>"), 256 + id);
    }
    let mut id = 512u32;
    let mut merges = String::from("#version: 0.2\n");
    for (a, b) in MERGES {
        merges.push_str(&format!("{a} {b}\n"));
        vocab.entry(format!("{a}{b}")).or_insert_with(|| {
            id += 1;
            id
        });
    }
    vocab.insert("<|startoftext|>".into(), BOS);
    vocab.insert("<|endoftext|>".into(), EOS);
    (vocab, merges)
}

fn both(vocab: &HashMap<String, u32>, merges: &str, context: usize) -> (Ml, Segment) {
    let json = serde_json::to_vec(vocab).unwrap();
    (Ml::from_json_and_merges(&json, merges, context).unwrap(), Segment::new(vocab.clone(), merges).unwrap())
}

/// What one tokenizer says about `text`: the ids up to and including the end token, the padded length, and whether it
/// cut the text.
#[derive(Debug, PartialEq)]
struct Out {
    ids: Vec<u32>,
    len: usize,
    truncated: bool,
}

fn run_ml(t: &Ml, text: &str) -> Out {
    let e = t.encode(text);
    Out { ids: e.ids[..=e.eos_index].to_vec(), len: e.ids.len(), truncated: e.truncated }
}

fn run_segment(t: &Segment, text: &str, context: usize) -> Out {
    let e = t.encode_checked(text, context, EOS);
    let n = e.valid.iter().filter(|v| **v).count();
    Out { ids: e.ids[..n].to_vec(), len: e.ids.len(), truncated: e.truncated }
}

#[test]
fn the_vocabulary_fits_the_embedding_table() {
    let (vocab, _) = vocab_and_merges();
    assert!(vocab.values().all(|id| usize::try_from(*id).unwrap() < VOCAB_SIZE));
}

#[test]
fn the_same_text_gives_the_same_ids() {
    let (vocab, merges) = vocab_and_merges();
    let at_cap = "sun ".repeat(MAX_QUERY_BYTES / 4);
    let every_char: String = (1u32..0x250).filter_map(char::from_u32).filter(|c| !c.is_whitespace()).flat_map(|c| [c, ' ']).collect();
    let cases: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("blank", " \t\n ".into()),
        ("plain", "the cat".into()),
        ("mixed case", "The CAT Sat ON the SUN".into()),
        ("whitespace runs", "  the \t\n  cat   dog  ".into()),
        ("merges", "cat dog the sun aa aaa aaaa".into()),
        ("contractions", "it's we're they've i'll i'm he'd can't".into()),
        ("digits", "a1b22 3333".into()),
        ("punctuation", "hello, world!! (the) \"cat\" -- ...".into()),
        (
            "non-ASCII mixed case",
            "\u{c9}COLE \u{dc}n\u{ef}code \u{391}\u{392}\u{393} \u{3a3}\u{39f}\u{3a3} \u{41f}\u{420}\u{418}\u{412}\u{415}\u{422} \u{c9}col".into(),
        ),
        ("combining and emoji", "e\u{301}e\u{301} \u{1F600}\u{1F600} \u{200d}x".into()),
        ("controls", "\u{0}\u{1}a\u{7f}\u{ffff}".into()),
        ("every character below U+0250", every_char),
        ("specials", "the <|endoftext|> cat <|startoftext|>sun<|endoftext|>dog".into()),
        ("specials, upper case", "<|STARTOFTEXT|> the <|EndOfText|> cat".into()),
        ("a special alone", "<|endoftext|>".into()),
        ("a broken special", "<|endoftext| <endoftext|>".into()),
        ("word of 256 bytes", "a".repeat(256)),
        ("word of 257 bytes", "a".repeat(257)),
        ("word of 300 bytes", "a".repeat(300)),
        ("word of 9000 bytes", "a".repeat(9000)),
        ("long word among others", format!("the {} cat", "a".repeat(400))),
        ("an 8 KiB prompt", at_cap.clone()),
        ("an 8 KiB prompt and a word", format!("{at_cap}cat")),
        ("12 000 bytes", "the cat sat on the sun. ".repeat(500)),
    ];
    for context in [4usize, 8, 16, 32, 77, 400, 5000] {
        let (ml, segment) = both(&vocab, &merges, context);
        for (name, text) in &cases {
            let m = run_ml(&ml, text);
            let s = run_segment(&segment, text, context);
            assert_eq!(m, s, "context {context}, case {name}");
            assert_eq!(m.len, context, "context {context}, case {name}: padded to the context");
        }
    }
}

/// Where the context is just full, both agree on what is cut and say so.
#[test]
fn both_cut_at_the_same_token_and_say_so() {
    let (vocab, merges) = vocab_and_merges();
    for context in 4usize..14 {
        let (ml, segment) = both(&vocab, &merges, context);
        // a word `the` is one piece: the body holds `context - 2` of them
        for words in 0usize..20 {
            let text = vec!["the"; words].join(" ");
            let (m, s) = (run_ml(&ml, &text), run_segment(&segment, &text, context));
            assert_eq!(m, s, "context {context}, {words} words");
            assert_eq!(m.truncated, words > context - 2, "context {context}, {words} words");
        }
    }
}

/// One byte under the cap, the cap and one over, as short words (only the byte cap can cut them): both read the same.
#[test]
fn the_byte_cap_reads_the_same_text() {
    let (vocab, merges) = vocab_and_merges();
    let (ml, segment) = both(&vocab, &merges, 8000);
    for extra in [0usize, 1, 2] {
        let text = format!("{}{}", "a ".repeat(MAX_QUERY_BYTES / 2 - 1), "b".repeat(1 + extra));
        assert_eq!(text.len(), MAX_QUERY_BYTES - 1 + extra);
        let (m, s) = (run_ml(&ml, &text), run_segment(&segment, &text, 8000));
        assert_eq!(m, s, "{} bytes", text.len());
        assert_eq!(m.truncated, text.len() > MAX_QUERY_BYTES, "{} bytes", text.len());
    }
}

/// The documented difference: a piece the vocabulary lacks is the end token in `lcc_segment` (the reference's
/// `encoder.get(piece, unk)`) and is left out in `lcc_ml`.
#[test]
fn a_piece_the_vocabulary_lacks_is_the_documented_difference() {
    let (mut vocab, merges) = vocab_and_merges();
    vocab.remove("the</w>"); // `t h` then `th e</w>` merge to a piece the vocabulary does not hold
    let (ml, segment) = both(&vocab, &merges, 16);
    let m = run_ml(&ml, "the sun");
    let s = run_segment(&segment, "the sun", 16);
    assert_ne!(m, s);
    let body = |o: &Out| o.ids[1..o.ids.len() - 1].to_vec();
    assert_eq!(body(&s).first(), Some(&EOS), "lcc_segment: the end token stands for it: {s:?}");
    let without_eos: Vec<u32> = body(&s).into_iter().filter(|id| *id != EOS).collect();
    assert_eq!(body(&m), without_eos, "lcc_ml: the piece is left out, the rest is the same");
    assert_eq!(body(&m).len(), 1);
    assert_eq!((s.ids.first(), s.ids.last()), (Some(&BOS), Some(&EOS)));
    // a text that needs no lacking piece is the same on both
    assert_eq!(run_ml(&ml, "sun cat"), run_segment(&segment, "sun cat", 16));
}

/// The other documented difference: the smallest context each accepts.
#[test]
fn the_smallest_context_is_the_documented_difference() {
    let (vocab, merges) = vocab_and_merges();
    let (ml, segment) = both(&vocab, &merges, 2);
    assert_eq!(ml.context_len(), 4);
    assert_eq!(segment.encode_checked("the cat", 2, EOS).ids.len(), 2);
}

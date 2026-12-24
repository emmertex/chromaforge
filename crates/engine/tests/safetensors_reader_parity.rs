//! The two `.safetensors` readers, `lcc_ml::weights::SafetensorsFile` and the one in `lcc_segment`, run on the same byte
//! strings: they must accept and refuse the same files.
//!
//! They cannot share code (no crate below both may hold it), so a limit or a check changed in one and not the other shows
//! up here. Where they differ on purpose the case says so in `Expect::Differ` and why; every other case is `Expect::Both`.
//!
//! The deliberate differences, all of one kind:
//!
//! | file                                                       | `lcc_segment` | `lcc_ml` | why                                                                  |
//! |------------------------------------------------------------|---------------|----------|----------------------------------------------------------------------|
//! | an entry of a dtype it cannot decode (`C64`, `F8_*`, `f32`) | lists it      | refuses  | SAM 3 carries `C64` rope tables it never reads; named if it is read  |
//! | an entry with no dtype, or a dtype that is not a string     | lists it      | refuses  | same: the entry is kept and the failure says so when it is read      |
//!
//! (A tensor is also *read* differently, not opened differently: `lcc_ml` decodes F16/BF16/F64 and refuses non-finite
//! values, `lcc_segment` reads F32 as it is. Nothing here reads a tensor.) The accepted files must also list the same
//! tensors with the same shapes.
#![cfg(feature = "sam")]

use std::path::PathBuf;

use lcc_ml::weights::{MAX_SAFETENSORS_HEADER_BYTES, MAX_TENSOR_BYTES, MAX_TENSOR_COUNT, SafetensorsFile};

enum Expect {
    /// Both readers accept (`true`) or both refuse (`false`).
    Both(bool),
    /// The readers differ on purpose: the segment reader accepts, the ml reader refuses.
    SegmentOnly { why: &'static str },
}

struct Case {
    name: String,
    /// The whole file, if it is not `length prefix + header + data`.
    raw: Option<Vec<u8>>,
    /// The first 8 bytes (little-endian), or the header's length if `None`.
    prefix: Option<u64>,
    header: Vec<u8>,
    /// Bytes after the header (a hole in the file, zeros).
    data_len: u64,
    expect: Expect,
}

fn case(name: &str, header: &str, data_len: u64, expect: Expect) -> Case {
    Case { name: name.to_string(), raw: None, prefix: None, header: header.as_bytes().to_vec(), data_len, expect }
}

fn with_prefix(name: &str, prefix: u64, header: &[u8], data_len: u64, expect: Expect) -> Case {
    Case { name: name.to_string(), raw: None, prefix: Some(prefix), header: header.to_vec(), data_len, expect }
}

fn entry(dtype: &str, shape: &str, start: u64, end: u64) -> String {
    format!(r#"{{"dtype":"{dtype}","shape":{shape},"data_offsets":[{start},{end}]}}"#)
}

fn write(dir: &std::path::Path, c: &Case) -> PathBuf {
    let p = dir.join(format!("{}.safetensors", c.name.replace([' ', '/', ':'], "_")));
    if let Some(raw) = &c.raw {
        std::fs::write(&p, raw).unwrap();
        return p;
    }
    let mut bytes = c.prefix.unwrap_or(c.header.len() as u64).to_le_bytes().to_vec();
    bytes.extend_from_slice(&c.header);
    std::fs::write(&p, bytes).unwrap();
    if c.data_len > 0 {
        let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        f.set_len(8 + c.header.len() as u64 + c.data_len).unwrap();
    }
    p
}

/// A header of exactly `len` bytes: a valid object padded with spaces.
fn header_of_len(len: u64) -> Vec<u8> {
    let mut h = br#"{"a":{"dtype":"U8","shape":[1],"data_offsets":[0,1]}}"#.to_vec();
    h.resize(usize::try_from(len).unwrap(), b' ');
    h
}

fn cases() -> Vec<Case> {
    let mut v = Vec::new();
    let ok = || Expect::Both(true);
    let bad = || Expect::Both(false);
    let one = |dtype: &str, shape: &str, s: u64, e: u64| format!(r#"{{"a":{}}}"#, entry(dtype, shape, s, e));

    // ---- files both accept
    v.push(case("one f32 tensor", &one("F32", "[2,2]", 0, 16), 16, ok()));
    v.push(case("empty object", "{}", 0, ok()));
    v.push(case("metadata is not a tensor", &format!(r#"{{"__metadata__":{{"format":"pt"}},"a":{}}}"#, entry("F32", "[1]", 0, 4)), 4, ok()));
    v.push(case("i64 beside f32", &format!(r#"{{"ids":{},"w":{}}}"#, entry("I64", "[1,2]", 0, 16), entry("F32", "[2]", 16, 24)), 24, ok()));
    v.push(case(
        "f16 bf16 and bool open",
        &format!(r#"{{"a":{},"b":{},"c":{}}}"#, entry("F16", "[2]", 0, 4), entry("BF16", "[2]", 4, 8), entry("BOOL", "[3]", 8, 11)),
        11,
        ok(),
    ));
    v.push(case("scalar", &one("F32", "[]", 0, 4), 4, ok()));
    v.push(case("zero-length tensor", &one("F32", "[0,5]", 0, 0), 0, ok()));
    v.push(case("bytes after the last tensor", &one("F32", "[1]", 0, 4), 400, ok()));
    v.push(case("a gap between tensors", &format!(r#"{{"a":{},"b":{}}}"#, entry("F32", "[1]", 0, 4), entry("F32", "[1]", 8, 12)), 12, ok()));
    v.push(case("overlapping tensors", &format!(r#"{{"a":{},"b":{}}}"#, entry("F32", "[2]", 0, 8), entry("F32", "[2]", 4, 12)), 12, ok()));
    v.push(case("tensors out of order", &format!(r#"{{"a":{},"b":{}}}"#, entry("F32", "[1]", 4, 8), entry("F32", "[1]", 0, 4)), 8, ok()));
    v.push(case(
        "a name listed twice: the later wins",
        &format!(r#"{{"a":{},"a":{}}}"#, entry("F32", "[1]", 0, 4), entry("F32", "[2]", 0, 8)),
        8,
        ok(),
    ));
    v.push(case("unknown keys in an entry", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0,4],"extra":{"x":1}}}"#, 4, ok()));
    v.push(case("tensor ends at the end of the file", &one("U8", "[16]", 0, 16), 16, ok()));

    // ---- the length prefix and the header's length
    v.push(Case { name: "file of 7 bytes".into(), raw: Some(vec![2, 0, 0, 0, 0, 0, 0]), prefix: None, header: vec![], data_len: 0, expect: bad() });
    v.push(Case { name: "empty file".into(), raw: Some(vec![]), prefix: None, header: vec![], data_len: 0, expect: bad() });
    v.push(with_prefix("header length zero", 0, b"{}", 0, bad()));
    v.push(with_prefix("header longer than the file", 1000, b"{}", 0, bad()));
    v.push(with_prefix("header one byte longer than the file", 3, b"{}", 0, bad()));
    v.push(with_prefix("header length u64 max", u64::MAX, b"{}", 0, bad()));
    v.push(with_prefix("header length wraps when 8 is added", u64::MAX - 7, b"{}", 0, bad()));
    v.push(Case {
        name: "header exactly at the cap".into(),
        raw: None,
        prefix: None,
        header: header_of_len(MAX_SAFETENSORS_HEADER_BYTES),
        data_len: 1,
        expect: ok(),
    });
    v.push(Case {
        name: "header one byte over the cap".into(),
        raw: None,
        prefix: None,
        header: header_of_len(MAX_SAFETENSORS_HEADER_BYTES + 1),
        data_len: 1,
        expect: bad(),
    });

    // ---- header content
    for (name, header) in [
        ("not json", "{"),
        ("an array", "[]"),
        ("a number", "4"),
        ("an entry that is a number", r#"{"a":5}"#),
        ("an empty entry", r#"{"a":{}}"#),
        ("no shape", r#"{"a":{"dtype":"F32","data_offsets":[0,4]}}"#),
        ("negative dim", r#"{"a":{"dtype":"F32","shape":[-1],"data_offsets":[0,4]}}"#),
        ("fractional dim", r#"{"a":{"dtype":"F32","shape":[1.5],"data_offsets":[0,4]}}"#),
        ("string dim", r#"{"a":{"dtype":"F32","shape":["1"],"data_offsets":[0,4]}}"#),
        ("shape not a list", r#"{"a":{"dtype":"F32","shape":1,"data_offsets":[0,4]}}"#),
        ("no offsets", r#"{"a":{"dtype":"F32","shape":[1]}}"#),
        ("three offsets", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0,4,4]}}"#),
        ("one offset", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0]}}"#),
        ("string offset", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0,"4"]}}"#),
        ("negative offset", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[-4,4]}}"#),
        ("fractional offset", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0,4.5]}}"#),
        ("offsets that are not a list", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":4}}"#),
        ("end before start", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[8,4]}}"#),
    ] {
        v.push(case(name, header, 16, bad()));
    }
    v.push(Case { name: "header not utf-8".into(), raw: None, prefix: None, header: b"\xff\xfe{}".to_vec(), data_len: 0, expect: bad() });

    // ---- offsets and sizes against the file and the shape
    v.push(case("tensor one byte past the end", &one("U8", "[17]", 0, 17), 16, bad()));
    v.push(case("tensor far past the end", &one("U8", "[1]", 0, 1_000_000), 16, bad()));
    v.push(case("end is u64 max", &one("U8", "[1]", 0, u64::MAX), 16, bad()));
    v.push(case("start and end near u64 max", &one("U8", "[1]", u64::MAX - 1, u64::MAX), 16, bad()));
    v.push(case("range shorter than the shape", &one("F32", "[3]", 0, 8), 16, bad()));
    v.push(case("range longer than the shape", &one("F32", "[1]", 0, 8), 16, bad()));
    v.push(case("i64 range that does not match", &one("I64", "[2]", 0, 8), 16, bad()));
    v.push(case("shape product overflows u64", &one("F32", "[4294967296,4294967296]", 0, 0), 0, bad()));
    v.push(case("shape product wraps to zero", &one("F32", "[4611686018427387904]", 0, 0), 0, bad()));
    v.push(case("shape product overflows and the range is reversed", &one("F32", "[4294967296,4294967296]", 8, 0), 16, bad()));
    v.push(case("one bad tensor among good ones", &format!(r#"{{"a":{},"b":{}}}"#, entry("F32", "[1]", 0, 4), entry("F32", "[1]", 4, 99)), 8, bad()));
    v.push(case("an entry of an unsized dtype is still range-checked", &one("C64", "[2]", 0, 160), 16, bad()));

    // ---- the limits, at and around each
    let many = |n: usize| {
        let list: Vec<String> = (0..n).map(|i| format!(r#""t{i}":{}"#, entry("U8", "[0]", 0, 0))).collect();
        format!("{{{}}}", list.join(","))
    };
    v.push(case("tensor count at the cap", &many(MAX_TENSOR_COUNT), 0, ok()));
    v.push(case("tensor count one over the cap", &many(MAX_TENSOR_COUNT + 1), 0, bad()));
    let sized = |bytes: u64| one("U8", &format!("[{bytes}]"), 0, bytes);
    v.push(case("tensor one byte under the cap", &sized(MAX_TENSOR_BYTES - 1), MAX_TENSOR_BYTES - 1, ok()));
    v.push(case("tensor at the cap", &sized(MAX_TENSOR_BYTES), MAX_TENSOR_BYTES, ok()));
    v.push(case("tensor one byte over the cap", &sized(MAX_TENSOR_BYTES + 1), MAX_TENSOR_BYTES + 1, bad()));

    // ---- the deliberate differences (see the table at the top)
    let c64 = Expect::SegmentOnly { why: "lcc_segment keeps a dtype it cannot decode (SAM 3's C64 rope tables) and names it if it is read" };
    let no_dtype = Expect::SegmentOnly { why: "lcc_segment keeps an entry without a usable dtype and says so when it is read" };
    v.push(case("c64 entry", &format!(r#"{{"f":{},"a":{}}}"#, entry("C64", "[2]", 0, 16), entry("F32", "[2]", 16, 24)), 24, c64));
    v.push(case("f8 entry", &one("F8_E4M3", "[4]", 0, 4), 4, Expect::SegmentOnly { why: "same as c64" }));
    v.push(case("lower-case dtype name", &one("f32", "[1]", 0, 4), 4, Expect::SegmentOnly { why: "same as c64" }));
    v.push(case("no dtype", r#"{"a":{"shape":[1],"data_offsets":[0,4]}}"#, 4, no_dtype));
    v.push(case("dtype is a number", r#"{"a":{"dtype":7,"shape":[1],"data_offsets":[0,4]}}"#, 4, Expect::SegmentOnly { why: "same as no dtype" }));
    v
}

fn verdict(ok: bool) -> &'static str {
    if ok { "accepts" } else { "refuses" }
}

#[test]
fn the_two_safetensors_readers_accept_and_refuse_the_same_files() {
    let dir = lcc_testkit::TempDir::new("safetensors-parity");
    let mut failures = Vec::new();
    for c in cases() {
        let path = write(&dir, &c);
        let seg = lcc_segment::people::open_for_parity(&path);
        let ml = SafetensorsFile::open(&path);
        let (want_seg, want_ml) = match &c.expect {
            Expect::Both(b) => (*b, *b),
            Expect::SegmentOnly { .. } => (true, false),
        };
        let (got_seg, got_ml) = (seg.is_ok(), ml.is_ok());
        if (got_seg, got_ml) != (want_seg, want_ml) {
            failures.push(format!(
                "{}: segment {} (want {}), ml {} (want {}); segment says {:?}, ml says {:?}",
                c.name,
                verdict(got_seg),
                verdict(want_seg),
                verdict(got_ml),
                verdict(want_ml),
                seg.as_ref().err(),
                ml.as_ref().err().map(|e| e.to_string()),
            ));
        } else if let (Ok(seg), Ok(ml)) = (&seg, &ml) {
            // an accepted file lists the same tensors, with the same shapes, in both
            for (name, shape) in seg {
                match ml.info(name) {
                    Some(info) if &info.shape == shape => {}
                    other => failures.push(format!("{}: tensor {name}: segment shape {shape:?}, ml {:?}", c.name, other.map(|i| &i.shape))),
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }
    assert!(failures.is_empty(), "the readers disagree:\n{}", failures.join("\n"));
}

#[test]
fn the_deliberate_differences_are_few_and_each_gives_its_reason() {
    let cs = cases();
    assert!(cs.iter().any(|c| matches!(c.expect, Expect::Both(true))));
    assert!(cs.iter().any(|c| matches!(c.expect, Expect::Both(false))));
    let reasons: Vec<&str> = cs.iter().filter_map(|c| if let Expect::SegmentOnly { why } = &c.expect { Some(*why) } else { None }).collect();
    assert!(!reasons.is_empty() && reasons.len() * 8 < cs.len(), "{} deliberate differences of {} cases", reasons.len(), cs.len());
    assert!(reasons.iter().all(|w| !w.is_empty()));
}

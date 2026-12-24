use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex};

use candle_core::{DType, Device, Shape, Tensor};
use candle_nn::var_builder::SimpleBackend;

use crate::{Error, Result};

struct Entry {
    /// `Err` holds the name of a dtype this reader cannot decode (the entry is kept so the failure names it).
    dtype: std::result::Result<DType, String>,
    shape: Vec<usize>,
    start: u64,
    end: u64,
}

pub struct Weights {
    file: Mutex<File>,
    entries: HashMap<String, Entry>,
    data_start: u64,
}

/// Largest header (the JSON index) accepted: the largest real checkpoint's is a few hundred KB (a few thousand entries of
/// about 150 bytes). The same limit as `lcc_ml::weights::MAX_SAFETENSORS_HEADER_BYTES`: the two readers refuse the same
/// files (`crates/engine/tests/safetensors_reader_parity.rs` runs both on one set of byte strings). 16 MiB is two orders
/// of magnitude over the real one and still a bounded allocation for a hostile file.
pub(crate) const MAX_HEADER_BYTES: u64 = 16 << 20;

/// Most tensors a checkpoint may list. The checkpoints this crate loads (SAM 3, SAM 2.1, OWLv2, BiRefNet, DINOv2,
/// Depth Anything, EoMT) list between a few hundred and a few thousand; 16384 is several times the largest, and far under
/// the header cap's million entries. Equal to `lcc_ml::weights::MAX_TENSOR_COUNT`.
pub(crate) const MAX_TENSORS: usize = 16_384;

/// Largest byte range one tensor may span. The largest tensor of any checkpoint loaded here is a token-embedding table
/// (49,408 x 1,024 f32, about 200 MB); 512 MiB is more than twice that, and `read` allocates this much for one tensor.
/// Equal to `lcc_ml::weights::MAX_TENSOR_BYTES`.
pub(crate) const MAX_TENSOR_BYTES: u64 = 512 << 20;

/// Bytes per element of a safetensors dtype this reader can size, by its name in the header (the dtypes
/// `lcc_ml::weights::Dtype` lists); `None` for one it cannot (`C64`, the `F8_*` types): that entry is kept unsized, and
/// named if it is ever read.
fn element_bytes(dtype: &str) -> Option<usize> {
    match dtype {
        "F64" | "I64" | "U64" => Some(8),
        "F32" | "I32" | "U32" => Some(4),
        "F16" | "BF16" | "I16" | "U16" => Some(2),
        "I8" | "U8" | "BOOL" => Some(1),
        _ => None,
    }
}

/// `Ok` when a header of `n` bytes (the file's first 8 bytes) is plausible for a file of `file_len` bytes.
fn check_header_len(n: u64, file_len: u64) -> std::result::Result<(), String> {
    if n == 0 {
        return Err("empty header".into());
    }
    if n > MAX_HEADER_BYTES {
        return Err(format!("header of {n} bytes is over the {MAX_HEADER_BYTES} byte limit (not a safetensors file?)"));
    }
    if n.saturating_add(8) > file_len {
        return Err(format!("header of {n} bytes runs past the end of the {file_len} byte file (incomplete download?)"));
    }
    Ok(())
}

impl Weights {
    pub fn open(path: &Path) -> Result<Arc<Self>> {
        let (mut file, file_len) = crate::plain_file::open(path)?;
        let mut len = [0u8; 8];
        file.read_exact(&mut len).map_err(|e| Error::Model(format!("{}: {e}", path.display())))?;
        let n = u64::from_le_bytes(len);
        check_header_len(n, file_len).map_err(|e| Error::Model(format!("{}: {e}", path.display())))?;
        let mut header = vec![0u8; usize::try_from(n).map_err(|_| Error::Model(format!("{}: header too large", path.display())))?];
        file.read_exact(&mut header).map_err(|e| Error::Model(format!("{}: {e}", path.display())))?;
        let header: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&header).map_err(|e| Error::Model(format!("{}: bad header: {e}", path.display())))?;
        if header.len() > MAX_TENSORS {
            return Err(Error::Model(format!("{}: lists {} tensors, more than the {MAX_TENSORS} allowed", path.display(), header.len())));
        }
        let mut entries = HashMap::new();
        for (name, v) in header {
            // `__metadata__` is a string map about the file (e.g. `format`), not a tensor; nothing here reads it.
            if name == "__metadata__" {
                continue;
            }
            let dtype_name = v.get("dtype").and_then(|d| d.as_str());
            let dtype = match dtype_name {
                Some("F32") => Ok(DType::F32),
                Some(other) => Err(other.to_string()),
                None => Err("(none given)".to_string()),
            };

            let shape: Vec<usize> = v
                .get("shape")
                .and_then(|s| s.as_array())
                .and_then(|a| a.iter().map(|x| x.as_u64().and_then(|x| usize::try_from(x).ok())).collect::<Option<Vec<usize>>>())
                .ok_or_else(|| Error::Model(format!("{name}: bad shape")))?;
            let offsets: Option<Vec<u64>> =
                v.get("data_offsets").and_then(|s| s.as_array()).and_then(|a| a.iter().map(|x| x.as_u64()).collect::<Option<Vec<u64>>>());
            let Some(&[start, end]) = offsets.as_deref() else { return Err(Error::Model(format!("{name}: bad data_offsets"))) };
            if end < start {
                return Err(Error::Model(format!("{name}: bad data_offsets (the end is before the start)")));
            }

            if end - start > MAX_TENSOR_BYTES {
                return Err(Error::Model(format!(
                    "{}: tensor {name} spans {} bytes, more than the {MAX_TENSOR_BYTES} byte limit",
                    path.display(),
                    end - start
                )));
            }

            // every dtype that can be sized is checked against its shape (as `lcc_ml::weights` does), not only F32, so a
            // damaged `I64` entry is refused by both readers; a dtype that cannot be sized is range-checked only
            if let Some(elem) = dtype_name.and_then(element_bytes) {
                // a shape whose byte size overflows (`None`) can match no range, and `end >= start` is checked above
                let want = shape.iter().try_fold(elem, |a, d| a.checked_mul(*d)).and_then(|w| u64::try_from(w).ok());
                if Some(end - start) != want {
                    return Err(Error::Model(format!("{name}: size does not match its shape")));
                }
            }

            if (8 + n).checked_add(end).is_none_or(|e| e > file_len) {
                return Err(Error::Model(format!("{}: tensor {name} lies outside the file (incomplete or damaged download?)", path.display())));
            }
            entries.insert(name, Entry { dtype, shape, start, end });
        }
        Ok(Arc::new(Self { file: Mutex::new(file), entries, data_start: 8 + n }))
    }

    pub fn shape(&self, name: &str) -> Option<&[usize]> {
        self.entries.get(name).map(|e| e.shape.as_slice())
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    pub fn has_prefix(&self, prefix: &str) -> bool {
        self.entries.keys().any(|k| k.starts_with(prefix))
    }

    pub fn read(&self, name: &str) -> Result<Tensor> {
        let e = self.entries.get(name).ok_or_else(|| Error::Model(format!("missing tensor `{name}`")))?;
        if let Err(dtype) = &e.dtype {
            return Err(Error::Model(format!("{name}: unsupported dtype {dtype} (the checkpoints are F32)")));
        }

        let len = usize::try_from(e.end.saturating_sub(e.start)).map_err(|_| Error::Model(format!("{name}: too large")))?;
        let mut bytes = vec![0u8; len];
        {
            let mut f = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            f.seek(SeekFrom::Start(self.data_start + e.start)).map_err(|err| Error::Model(format!("{name}: {err}")))?;
            f.read_exact(&mut bytes).map_err(|err| Error::Model(format!("{name}: {err}")))?;
        }
        let v: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        Ok(Tensor::from_vec(v, e.shape.as_slice(), &Device::Cpu)?)
    }
}

/// What `Weights::open` makes of the file at `path`, as the sorted tensor names with their shapes (or the error's text):
/// for `crates/engine/tests/safetensors_reader_parity.rs`, which runs this reader and `lcc_ml::weights::SafetensorsFile`
/// on the same files. Not part of the crate's API (re-exported hidden from `people`, the one public module of this crate's
/// own files; it goes when `weights` is public).
pub fn open_for_parity(path: &Path) -> std::result::Result<Vec<(String, Vec<usize>)>, String> {
    let w = Weights::open(path).map_err(|e| e.to_string())?;
    let mut all: Vec<(String, Vec<usize>)> = w.entries.iter().map(|(k, e)| (k.clone(), e.shape.clone())).collect();
    all.sort();
    Ok(all)
}

pub struct Backend(pub Arc<Weights>);

impl SimpleBackend for Backend {
    fn get(&self, s: Shape, name: &str, _h: candle_nn::Init, dtype: DType, dev: &Device) -> candle_core::Result<Tensor> {
        if let Some(stored) = self.0.shape(name)
            && stored != s.dims()
        {
            candle_core::bail!("shape mismatch for {name}: expected {s:?}, got {stored:?}")
        }
        self.get_unchecked(name, dtype, dev)
    }

    fn get_unchecked(&self, name: &str, dtype: DType, dev: &Device) -> candle_core::Result<Tensor> {
        let t = self.0.read(name).map_err(|e| candle_core::Error::Msg(e.to_string()))?;
        t.to_dtype(dtype)?.to_device(dev)
    }

    fn contains_tensor(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn write(name: &str, header: &str, data_len: usize) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("lc-weights-{name}-{}.safetensors", std::process::id()));
        let mut b = (header.len() as u64).to_le_bytes().to_vec();
        b.extend_from_slice(header.as_bytes());
        b.extend(std::iter::repeat_n(0u8, data_len));
        std::fs::write(&p, b).unwrap();
        p
    }

    #[test]
    fn wrong_expected_shape_fails_before_the_data_is_read() {
        let p = write("shape", r#"{"a":{"dtype":"F32","shape":[2,2],"data_offsets":[0,16]}}"#, 16);
        let backend = Backend(Weights::open(&p).unwrap());
        let ok = backend.get(Shape::from((2, 2)), "a", candle_nn::Init::Const(0.0), DType::F32, &Device::Cpu).unwrap();
        assert_eq!(ok.dims(), &[2, 2]);

        std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_len(8).unwrap();
        let err = backend.get(Shape::from((3, 3)), "a", candle_nn::Init::Const(0.0), DType::F32, &Device::Cpu).unwrap_err().to_string();
        assert!(err.contains("shape mismatch"), "{err}");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn a_tensor_of_another_dtype_fails_when_read_not_when_opened() {
        let p = write(
            "c64",
            r#"{"freqs_cis":{"dtype":"C64","shape":[2],"data_offsets":[0,16]},"a":{"dtype":"F32","shape":[2],"data_offsets":[16,24]}}"#,
            24,
        );
        let w = Weights::open(&p).unwrap();
        assert!(w.contains("freqs_cis"));
        let err = w.read("freqs_cis").unwrap_err().to_string();
        assert!(err.contains("unsupported dtype") && err.contains("C64"), "{err}");
        assert_eq!(w.read("a").unwrap().dims(), &[2]);
        let _ = std::fs::remove_file(p);
    }

    fn open_err(p: &std::path::Path) -> String {
        Weights::open(p).err().map(|e| e.to_string()).unwrap_or_default()
    }

    #[test]
    fn the_header_length_is_checked_at_and_around_each_limit() {
        // the byte cap: at it is fine, one over is refused (the file is long enough in both)
        assert!(check_header_len(MAX_HEADER_BYTES, u64::MAX).is_ok());
        assert!(check_header_len(MAX_HEADER_BYTES - 1, u64::MAX).is_ok());
        assert!(check_header_len(MAX_HEADER_BYTES + 1, u64::MAX).unwrap_err().contains("limit"));
        // the file length: a header that ends exactly at the end of the file is fine, one byte more is not
        assert!(check_header_len(100, 108).is_ok());
        assert!(check_header_len(100, 107).unwrap_err().contains("past the end"));
        assert!(check_header_len(100, 109).is_ok());
        // empty, smallest, and a length that would wrap when 8 is added
        assert!(check_header_len(0, 100).unwrap_err().contains("empty"));
        assert!(check_header_len(1, 9).is_ok());
        assert!(check_header_len(u64::MAX, u64::MAX).is_err());
        assert!(check_header_len(u64::MAX - 7, u64::MAX).is_err());
    }

    #[test]
    fn a_header_that_fills_the_file_exactly_is_a_checkpoint_without_tensors() {
        let p = write("empty-ok", "{}", 0);
        assert!(!Weights::open(&p).unwrap().contains("a"));
        let _ = std::fs::remove_file(&p);

        // 8 + n == file_len + 1: the header is one byte longer than what follows the length
        let p = std::env::temp_dir().join(format!("lc-weights-trunc-{}.safetensors", std::process::id()));
        let mut b = 3u64.to_le_bytes().to_vec();
        b.extend_from_slice(b"{}");
        std::fs::write(&p, b).unwrap();
        assert!(open_err(&p).contains("past the end"), "{}", open_err(&p));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_size_that_overflows_is_refused_not_wrapped() {
        // 4 bytes x 2^62 elements is 2^64: a wrapping product is 0, which would match the range [0, 0]
        let p = write("mulwrap", r#"{"a":{"dtype":"F32","shape":[4611686018427387904],"data_offsets":[0,0]}}"#, 0);
        assert!(open_err(&p).contains("size does not match"), "{}", open_err(&p));
        let _ = std::fs::remove_file(&p);

        // a shape whose size overflows next to a range that ends before it starts: neither side exists
        let p = write("bothnone", r#"{"a":{"dtype":"F32","shape":[4294967296,4294967296],"data_offsets":[8,0]}}"#, 16);
        assert!(Weights::open(&p).is_err());
        let _ = std::fs::remove_file(&p);

        // an end so large that adding the header size would wrap back inside the file: refused (by the per-tensor cap, which
        // comes first, so the sum in the bounds check never sees a number that large)
        let p = write("addwrap", r#"{"a":{"dtype":"U8","shape":[1],"data_offsets":[0,18446744073709551615]}}"#, 16);
        assert!(open_err(&p).contains("byte limit"), "{}", open_err(&p));
        let _ = std::fs::remove_file(&p);
        let p = write("addwrap2", r#"{"a":{"dtype":"C64","shape":[1],"data_offsets":[18446744073709551614,18446744073709551615]}}"#, 16);
        assert!(Weights::open(&p).is_err());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_tensor_ending_at_the_end_of_the_file_is_inside_it_and_one_byte_more_is_not() {
        let hdr = |end: u64| format!(r#"{{"a":{{"dtype":"U8","shape":[{end}],"data_offsets":[0,{end}]}}}}"#);
        let p = write("end-at", &hdr(16), 16);
        assert!(Weights::open(&p).is_ok());
        let _ = std::fs::remove_file(&p);
        let p = write("end-over", &hdr(17), 16);
        assert!(open_err(&p).contains("outside the file"), "{}", open_err(&p));
        let _ = std::fs::remove_file(&p);
        let p = write("end-under", &hdr(15), 16);
        assert!(Weights::open(&p).is_ok());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn malformed_data_offsets_are_refused() {
        for (k, offsets) in ["[0,8,8]", "[0]", "[]", "[8,0]", r#"[0,"x",8]"#, "[0,8.5]", "[-1,8]", "null", "8"].into_iter().enumerate() {
            let f = write(&format!("off{k}"), &format!(r#"{{"a":{{"dtype":"F32","shape":[2],"data_offsets":{offsets}}}}}"#), 8);
            let err = open_err(&f);
            assert!(err.contains("data_offsets"), "{offsets}: {err}");
            let _ = std::fs::remove_file(f);
        }
    }

    #[test]
    fn unusual_headers_are_refused_or_skipped_as_documented() {
        // not an object / not JSON / not UTF-8 / empty object
        for (k, header) in [&b"[]"[..], b"4", b"{", b"\xff\xfe{}", b""].into_iter().enumerate() {
            let p = std::env::temp_dir().join(format!("lc-weights-odd{k}-{}.safetensors", std::process::id()));
            let mut b = (header.len() as u64).to_le_bytes().to_vec();
            b.extend_from_slice(header);
            std::fs::write(&p, b).unwrap();
            assert!(Weights::open(&p).is_err(), "{header:?}");
            let _ = std::fs::remove_file(&p);
        }

        // `__metadata__` is not a tensor
        let p = write("meta", r#"{"__metadata__":{"format":"pt"},"a":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#, 4);
        let w = Weights::open(&p).unwrap();
        assert!(!w.contains("__metadata__") && w.contains("a"));
        let _ = std::fs::remove_file(&p);

        // a name listed twice: the later entry wins (serde_json's map), which this reader does not detect
        let p = write("dup", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0,4]},"a":{"dtype":"F32","shape":[2],"data_offsets":[0,8]}}"#, 8);
        assert_eq!(Weights::open(&p).unwrap().shape("a"), Some(&[2][..]));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn an_i64_tensor_is_listed_and_named_when_read() {
        let p =
            write("i64", r#"{"ids":{"dtype":"I64","shape":[2],"data_offsets":[0,16]},"a":{"dtype":"F32","shape":[1],"data_offsets":[16,20]}}"#, 20);
        let w = Weights::open(&p).unwrap();
        assert!(w.contains("ids"));
        let err = w.read("ids").unwrap_err().to_string();
        assert!(err.contains("unsupported dtype I64"), "{err}");
        assert!(w.read("a").is_ok());
        let _ = std::fs::remove_file(&p);

        // an I64 entry is range-checked like any other
        let p = write("i64out", r#"{"ids":{"dtype":"I64","shape":[2],"data_offsets":[0,16]}}"#, 8);
        assert!(open_err(&p).contains("outside the file"), "{}", open_err(&p));
        let _ = std::fs::remove_file(&p);

        // ... and sized against its shape like any other (both safetensors readers refuse it)
        let p = write("i64size", r#"{"ids":{"dtype":"I64","shape":[2],"data_offsets":[0,8]}}"#, 8);
        assert!(open_err(&p).contains("size does not match"), "{}", open_err(&p));
        let _ = std::fs::remove_file(&p);

        // a tensor without a dtype says so instead of printing `None`
        let p = write("nodtype", r#"{"a":{"shape":[1],"data_offsets":[0,4]}}"#, 4);
        let err = Weights::open(&p).unwrap().read("a").unwrap_err().to_string();
        assert!(err.contains("unsupported dtype") && !err.contains("None"), "{err}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn one_tensor_may_span_the_cap_and_not_a_byte_more() {
        // sparse files: only the header is written, the data is a hole (nothing is read at open)
        let sparse = |name: &str, tensor: u64| {
            let hdr = format!(r#"{{"a":{{"dtype":"U8","shape":[{tensor}],"data_offsets":[0,{tensor}]}}}}"#);
            let p = write(name, &hdr, 0);
            let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_len(8 + hdr.len() as u64 + tensor).unwrap();
            p
        };
        for (name, size, ok) in
            [("cap-under", MAX_TENSOR_BYTES - 1, true), ("cap-at", MAX_TENSOR_BYTES, true), ("cap-over", MAX_TENSOR_BYTES + 1, false)]
        {
            let p = sparse(name, size);
            let got = Weights::open(&p);
            assert_eq!(got.is_ok(), ok, "{size}: {}", got.err().map(|e| e.to_string()).unwrap_or_default());
            if !ok {
                assert!(open_err(&p).contains("byte limit"), "{}", open_err(&p));
            }
            let _ = std::fs::remove_file(&p);
        }
    }

    #[test]
    fn a_header_listing_too_many_tensors_is_refused() {
        let entry = |i: usize| format!(r#""t{i}":{{"dtype":"U8","shape":[0],"data_offsets":[0,0]}}"#);
        let list = |n: usize| format!("{{{}}}", (0..n).map(entry).collect::<Vec<_>>().join(","));
        let p = write("many-ok", &list(MAX_TENSORS), 0);
        assert!(Weights::open(&p).is_ok());
        let _ = std::fs::remove_file(&p);
        let p = write("many-over", &list(MAX_TENSORS + 1), 0);
        assert!(open_err(&p).contains("tensors, more than"), "{}", open_err(&p));
        let _ = std::fs::remove_file(&p);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_or_pipe_is_not_read_as_a_checkpoint() {
        let d = std::env::temp_dir().join(format!("lc-weights-dir-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(open_err(&d).contains("not a regular file"), "{}", open_err(&d));
        let fifo = d.join("model.safetensors");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success());
        if made {
            // opening a pipe for reading would block until a writer shows up: this returns at once
            assert!(open_err(&fifo).contains("not a regular file"), "{}", open_err(&fifo));
        } else {
            lcc_testkit::skip!(System, "mkfifo is not available");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn tensors_must_lie_inside_the_file() {
        let ok = write("ok", r#"{"a":{"dtype":"F32","shape":[2,2],"data_offsets":[0,16]}}"#, 16);
        let w = Weights::open(&ok).unwrap();
        assert_eq!(w.read("a").unwrap().dims(), &[2, 2]);

        let short = write("short", r#"{"a":{"dtype":"F32","shape":[2,2],"data_offsets":[0,16]}}"#, 8);
        assert!(Weights::open(&short).err().unwrap().to_string().contains("outside the file"));

        let huge = write("huge", r#"{"a":{"dtype":"F32","shape":[1073741824,1073741824],"data_offsets":[0,4611686018427387904]}}"#, 16);
        assert!(Weights::open(&huge).is_err());
        let wrap = write("wrap", r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[18446744073709551612,18446744073709551616]}}"#, 16);
        assert!(Weights::open(&wrap).is_err());

        let p = std::env::temp_dir().join(format!("lc-weights-hdr-{}.safetensors", std::process::id()));
        std::fs::write(&p, 1000u64.to_le_bytes()).unwrap();
        assert!(Weights::open(&p).is_err());

        let mut bad = Vec::new();
        for (k, shape) in ["[2,-2]", "[2,2.5]", "[2,\"2\"]", "null", "4"].into_iter().enumerate() {
            let f = write(&format!("dim{k}"), &format!(r#"{{"a":{{"dtype":"F32","shape":{shape},"data_offsets":[0,8]}}}}"#), 8);
            let err = Weights::open(&f).err().map(|e| e.to_string()).unwrap_or_default();
            assert!(err.contains("bad shape"), "{shape}: {err}");
            bad.push(f);
        }
        let missing = write("noshape", r#"{"a":{"dtype":"F32","data_offsets":[0,4]}}"#, 4);
        assert!(Weights::open(&missing).is_err(), "a tensor without a shape is refused");
        bad.push(missing);
        for f in [ok, short, huge, wrap, p].into_iter().chain(bad) {
            let _ = std::fs::remove_file(f);
        }
    }
}

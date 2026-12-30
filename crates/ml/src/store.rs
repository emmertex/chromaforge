//! On-disk and in-memory embedding cache (`ml-embeddings-<model-id>.bin` beside the library).
//!
//! Each record stores `(photo_id: u64, fingerprint: u64, unit_embedding: [f32; dim])` under a versioned header tagged
//! with `<model-id>@<sha256-prefix>`. Switching or updating a model mismatches the tag and starts a clean store;
//! replacing a photo's file on disk changes its `fingerprint` and re-queues that photo without touching the rest.

use std::collections::{BTreeMap, HashSet};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// File magic for the binary embedding store.
pub const STORE_MAGIC: &[u8; 4] = b"LCME";

/// Binary format version.
pub const STORE_VERSION: u32 = 1;

/// Maximum model tag length in bytes.
pub const MAX_TAG_BYTES: usize = 256;

/// Maximum embedding dimension accepted from disk: the manifest's limit (the one definition, so a model the manifest
/// allows is never refused by the store), in the store's header width.
pub const MAX_EMBED_DIM: u32 = {
    // Evaluated at compile time: raising the manifest limit past the header width fails the build, not a load.
    assert!(crate::manifest::MAX_EMBED_DIM <= u32::MAX as usize);
    crate::manifest::MAX_EMBED_DIM as u32
};

/// What a loaded record costs beyond its numbers: the id and fingerprint, the vector's header, its share of the tree
/// and the allocator's rounding. An estimate on the high side.
const RECORD_OVERHEAD: u64 = 96;

/// Memory one record of `dim` numbers takes once loaded.
pub fn resident_record_bytes(dim: u32) -> u64 {
    u64::from(dim).saturating_mul(4).saturating_add(RECORD_OVERHEAD)
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum StoreError {
    #[error(
        "the search index holds {records} photos and needs about {} MB of memory, more than the {} MB this computer can give it; the index file is left as it is",
        .needed >> 20, .limit >> 20
    )]
    OverMachineLimit { records: u64, needed: u64, limit: u64 },
    #[error("embedding store header is truncated or has invalid magic")]
    BadMagic,
    #[error("unsupported embedding store version {0} (expected {STORE_VERSION})")]
    UnsupportedVersion(u32),
    #[error("invalid model tag in embedding store")]
    InvalidTag,
    #[error("embedding store tag {found:?} does not match expected {expected:?}")]
    TagMismatch { expected: String, found: String },
    #[error("embedding store dimension {0} is out of range (1..={MAX_EMBED_DIM})")]
    InvalidDim(u32),
    #[error("embedding dimension {found} does not match store dimension {expected}")]
    DimMismatch { expected: u32, found: u32 },
    #[error("embedding contains non-finite values or zero norm")]
    NonFiniteEmbedding,
    #[error("cannot read the search index {path}: {message}")]
    Read { path: String, message: String },
    #[error("cannot write embedding store {path}: {message}")]
    Io { path: String, message: String },
}

/// One stored photo embedding entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub photo_id: u64,
    pub fingerprint: u64,
    pub embedding: Vec<f32>,
}

/// One similarity match returned by [`Store::search`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    pub photo_id: u64,
    pub score: f32,
}

/// In-memory embedding index backed by an atomic binary file beside the catalog.
#[derive(Debug, Clone, PartialEq)]
pub struct Store {
    tag: String,
    dim: u32,
    records: BTreeMap<u64, Record>,
    dirty: bool,
    /// Memory the records may take, when the caller gave a figure; the same figure bounds loading and adding, so a
    /// store never grows into a file the same computer would refuse.
    limit: Option<u64>,
}

/// Deterministic 64-bit fingerprint of a photo's content key (`size + mtime + path/hash`).
pub fn fingerprint(content_key: &str) -> u64 {
    let digest = Sha256::digest(content_key.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(digest.get(..8).unwrap_or(&[0u8; 8]));
    u64::from_le_bytes(bytes)
}

/// Normalize `v` in place to unit L2 norm. Returns `false` if any component is non-finite or the norm is zero.
pub fn l2_normalize(v: &mut [f32]) -> bool {
    if v.is_empty() || v.iter().any(|x| !x.is_finite()) {
        return false;
    }
    let mut sum_sq = 0.0f64;
    for &x in v.iter() {
        sum_sq += (x as f64) * (x as f64);
    }
    let norm = sum_sq.sqrt();
    if !norm.is_finite() || norm <= 1e-12 {
        return false;
    }
    let inv = (1.0 / norm) as f32;
    for x in v.iter_mut() {
        *x *= inv;
    }
    true
}

/// Cosine similarity between two equal-length vectors (returns `0.0` if lengths differ or either has non-finite values).
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return 0.0;
        }
        let xf = x as f64;
        let yf = y as f64;
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    let denom = (na * nb).sqrt();
    if !denom.is_finite() || denom <= 1e-12 {
        return 0.0;
    }
    (dot / denom).clamp(-1.0, 1.0) as f32
}

/// File name for a model's embedding store beside the catalog (`ml-embeddings-<id>.bin`).
pub fn store_file_name(model_id: &str) -> String {
    let safe: String = model_id.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
    format!("ml-embeddings-{safe}.bin")
}

impl Store {
    /// Create an empty store for `tag` and `dim`.
    pub fn new(tag: impl Into<String>, dim: u32) -> Result<Self, StoreError> {
        let tag = tag.into();
        if tag.is_empty() || tag.len() > MAX_TAG_BYTES {
            return Err(StoreError::InvalidTag);
        }
        if dim == 0 || dim > MAX_EMBED_DIM {
            return Err(StoreError::InvalidDim(dim));
        }
        Ok(Self { tag, dim, records: BTreeMap::new(), dirty: false, limit: None })
    }

    /// Bound the memory the records may take (`None`: no bound).
    pub fn set_limit(&mut self, limit: Option<u64>) {
        self.limit = limit;
    }

    /// Whether one more photo would pass the memory bound.
    pub fn is_full(&self) -> bool {
        self.over_limit(self.records.len() as u64 + 1).is_some()
    }

    /// The refusal for holding `records` records, if the bound doesn't allow it.
    fn over_limit(&self, records: u64) -> Option<StoreError> {
        let limit = self.limit?;
        let needed = records.saturating_mul(resident_record_bytes(self.dim));
        (needed > limit).then_some(StoreError::OverMachineLimit { records, needed, limit })
    }

    pub fn tag(&self) -> &str {
        &self.tag
    }

    pub fn dim(&self) -> u32 {
        self.dim
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The photo ids the store holds records for, in ascending order.
    pub fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.records.keys().copied()
    }

    /// Whether `photo_id` has a cached embedding matching `fingerprint`.
    pub fn has(&self, photo_id: u64, fingerprint: u64) -> bool {
        self.records.get(&photo_id).is_some_and(|r| r.fingerprint == fingerprint)
    }

    /// Borrow the cached unit-norm embedding for `photo_id` if its `fingerprint` matches.
    pub fn get(&self, photo_id: u64, fingerprint: u64) -> Option<&[f32]> {
        let rec = self.records.get(&photo_id)?;
        (rec.fingerprint == fingerprint).then_some(rec.embedding.as_slice())
    }

    /// Borrow the cached record for `photo_id` regardless of fingerprint.
    pub fn get_record(&self, photo_id: u64) -> Option<&Record> {
        self.records.get(&photo_id)
    }

    /// Insert or replace the embedding for `photo_id` (normalizing it to unit L2 norm).
    pub fn insert(&mut self, photo_id: u64, fingerprint: u64, mut embedding: Vec<f32>) -> Result<(), StoreError> {
        if embedding.len() != self.dim as usize {
            return Err(StoreError::DimMismatch { expected: self.dim, found: embedding.len() as u32 });
        }
        if !l2_normalize(&mut embedding) {
            return Err(StoreError::NonFiniteEmbedding);
        }
        if !self.records.contains_key(&photo_id)
            && let Some(refusal) = self.over_limit(self.records.len() as u64 + 1)
        {
            return Err(refusal);
        }
        self.records.insert(photo_id, Record { photo_id, fingerprint, embedding });
        self.dirty = true;
        Ok(())
    }

    /// Remove a photo's cached embedding.
    pub fn remove(&mut self, photo_id: u64) -> bool {
        let removed = self.records.remove(&photo_id).is_some();
        if removed {
            self.dirty = true;
        }
        removed
    }

    /// Retain only photos matching `keep`.
    pub fn retain<F: FnMut(u64) -> bool>(&mut self, mut keep: F) {
        let before = self.records.len();
        self.records.retain(|&id, _| keep(id));
        if self.records.len() != before {
            self.dirty = true;
        }
    }

    /// Rank cached embeddings by cosine similarity to `query`.
    pub fn search(&self, query: &[f32], top_k: usize, threshold: f32, allowed: Option<&HashSet<u64>>) -> Result<Vec<Hit>, StoreError> {
        if query.len() != self.dim as usize {
            return Err(StoreError::DimMismatch { expected: self.dim, found: query.len() as u32 });
        }
        let mut q = query.to_vec();
        if !l2_normalize(&mut q) {
            return Err(StoreError::NonFiniteEmbedding);
        }
        if top_k == 0 {
            return Ok(Vec::new());
        }
        let min_score = if threshold.is_finite() { threshold } else { -1.0 };
        let mut hits: Vec<Hit> = self
            .records
            .values()
            .filter(|rec| allowed.is_none_or(|set| set.contains(&rec.photo_id)))
            .filter_map(|rec| {
                // Both `q` and `rec.embedding` are unit-norm, so dot product equals cosine similarity.
                let mut dot = 0.0f32;
                for (&a, &b) in q.iter().zip(rec.embedding.iter()) {
                    dot += a * b;
                }
                let score = dot.clamp(-1.0, 1.0);
                (score >= min_score).then_some(Hit { photo_id: rec.photo_id, score })
            })
            .collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.photo_id.cmp(&b.photo_id)));
        hits.truncate(top_k);
        Ok(hits)
    }

    /// Serialize the store to its binary representation.
    pub fn encode(&self) -> Vec<u8> {
        let header_bytes = 4 + 4 + 2 + self.tag.len().min(MAX_TAG_BYTES) + 4 + 4;
        let records = (self.records.len() as u64).saturating_mul(16 + 4 * u64::from(self.dim));
        let mut out = Vec::with_capacity(header_bytes.saturating_add(usize::try_from(records).unwrap_or(0)));
        // (writing into a Vec can't fail)
        let _ = self.write_to(&mut out);
        out
    }

    /// Write the binary representation to `out`, record by record.
    fn write_to<W: Write>(&self, out: &mut W) -> std::io::Result<()> {
        let tag_bytes = self.tag.as_bytes();
        let tag_len = tag_bytes.len().min(MAX_TAG_BYTES);
        out.write_all(STORE_MAGIC)?;
        out.write_all(&STORE_VERSION.to_le_bytes())?;
        out.write_all(&(tag_len as u16).to_le_bytes())?;
        out.write_all(tag_bytes.get(..tag_len).unwrap_or(&[]))?;
        out.write_all(&self.dim.to_le_bytes())?;
        out.write_all(&u32::try_from(self.records.len()).unwrap_or(u32::MAX).to_le_bytes())?;
        for rec in self.records.values() {
            out.write_all(&rec.photo_id.to_le_bytes())?;
            out.write_all(&rec.fingerprint.to_le_bytes())?;
            for &v in &rec.embedding {
                out.write_all(&v.to_le_bytes())?;
            }
        }
        Ok(())
    }

    /// Decode a binary store buffer, optionally enforcing `expected_tag` and `expected_dim`.
    ///
    /// A truncated trailing record (for example from an interrupted append before a power loss) is ignored cleanly so
    /// all complete records before it survive.
    pub fn decode(bytes: &[u8], expected_tag: Option<&str>, expected_dim: Option<u32>) -> Result<Self, StoreError> {
        let mut input = bytes;
        Self::read_from(&mut input, bytes.len() as u64, expected_tag, expected_dim, None)
    }

    /// Read a store of `len` bytes from `input`, one record at a time. `limit` bounds the memory the records may take:
    /// it is checked against `len` before any record is read.
    fn read_from<R: Read>(
        input: &mut R,
        len: u64,
        expected_tag: Option<&str>,
        expected_dim: Option<u32>,
        limit: Option<u64>,
    ) -> Result<Self, StoreError> {
        let magic: [u8; 4] = read_array(input)?;
        if &magic != STORE_MAGIC {
            return Err(StoreError::BadMagic);
        }
        let version = u32::from_le_bytes(read_array(input)?);
        if version != STORE_VERSION {
            return Err(StoreError::UnsupportedVersion(version));
        }
        let tag_len = usize::from(u16::from_le_bytes(read_array(input)?));
        if tag_len == 0 || tag_len > MAX_TAG_BYTES {
            return Err(StoreError::InvalidTag);
        }
        let mut tag_bytes = vec![0u8; tag_len];
        if read_full(input, &mut tag_bytes)? != tag_len {
            return Err(StoreError::BadMagic);
        }
        let tag = String::from_utf8(tag_bytes).map_err(|_| StoreError::InvalidTag)?;
        if let Some(exp) = expected_tag
            && tag != exp
        {
            return Err(StoreError::TagMismatch { expected: exp.to_string(), found: tag });
        }
        let dim = u32::from_le_bytes(read_array(input)?);
        if dim == 0 || dim > MAX_EMBED_DIM {
            return Err(StoreError::InvalidDim(dim));
        }
        if let Some(exp_dim) = expected_dim
            && dim != exp_dim
        {
            return Err(StoreError::DimMismatch { expected: exp_dim, found: dim });
        }
        // (the declared record count is not trusted for anything: the records present are read)
        let _declared = u32::from_le_bytes(read_array(input)?);

        let vec_bytes = (dim as usize).checked_mul(4).ok_or(StoreError::InvalidDim(dim))?;
        let record_stride = 16usize.checked_add(vec_bytes).ok_or(StoreError::InvalidDim(dim))?;
        let header = 4 + 4 + 2 + tag_len as u64 + 4 + 4;
        let records_on_disk = len.saturating_sub(header) / record_stride as u64;

        let mut store = Self::new(tag, dim)?;
        store.limit = limit;
        if let Some(refusal) = store.over_limit(records_on_disk) {
            return Err(refusal);
        }
        let mut record = vec![0u8; record_stride];
        loop {
            if read_full(input, &mut record)? < record_stride {
                break;
            }
            let photo_id = read_u64_le(&record, 0).ok_or(StoreError::BadMagic)?;
            let fp = read_u64_le(&record, 8).ok_or(StoreError::BadMagic)?;
            // (a file that grew since its length was read is bound like any other)
            if let Some(refusal) = store.over_limit(store.records.len() as u64 + 1) {
                return Err(refusal);
            }
            let mut emb = Vec::new();
            if emb.try_reserve_exact(dim as usize).is_err() {
                let records = store.records.len() as u64 + 1;
                let needed = records.saturating_mul(resident_record_bytes(dim));
                return Err(StoreError::OverMachineLimit { records, needed, limit: limit.unwrap_or(needed) });
            }
            for &chunk in record.get(16..).unwrap_or(&[]).as_chunks::<4>().0 {
                emb.push(f32::from_le_bytes(chunk));
            }
            if !l2_normalize(&mut emb) {
                return Err(StoreError::NonFiniteEmbedding);
            }
            store.records.insert(photo_id, Record { photo_id, fingerprint: fp, embedding: emb });
        }
        store.dirty = false;
        Ok(store)
    }

    /// The store at `path` for `(expected_tag, expected_dim)`, holding at most `limit` bytes of records.
    ///
    /// A file that isn't there, belongs to another model version or is damaged gives a fresh empty store. A file that
    /// is there and can't be read, or holds more than `limit` allows, is an error: the caller must then not write over
    /// it, because it may be whole.
    pub fn load(path: &Path, expected_tag: &str, expected_dim: u32, limit: Option<u64>) -> Result<Self, StoreError> {
        let fresh =
            || Self { tag: expected_tag.to_string(), dim: expected_dim.clamp(1, MAX_EMBED_DIM), records: BTreeMap::new(), dirty: false, limit };
        let cannot_read = |message: String| StoreError::Read { path: path.display().to_string(), message };
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(fresh()),
            Err(e) => return Err(cannot_read(e.to_string())),
        };
        if !meta.is_file() {
            return Err(cannot_read("it is not a file".to_string()));
        }
        let file = std::fs::File::open(path).map_err(|e| cannot_read(e.to_string()))?;
        match Self::read_from(&mut BufReader::new(file), meta.len(), Some(expected_tag), Some(expected_dim), limit) {
            Ok(store) => Ok(store),
            Err(StoreError::Read { message, .. }) => Err(cannot_read(message)),
            Err(err @ StoreError::OverMachineLimit { .. }) => Err(err),
            Err(err) => {
                log::warn!("resetting ML embedding store {} ({err})", path.display());
                Ok(fresh())
            }
        }
    }

    /// The store at `path` whatever model version made it, holding at most `limit` bytes of records.
    ///
    /// A restore reads a backup's index of any model version and compares the tag and dimension itself, so this is
    /// that reader: the file's own tag and dimension, one record at a time. Unlike [`Store::load`] nothing is reset
    /// to an empty store: a file that isn't there, isn't a file, can't be read or holds more than `limit` allows is
    /// an error every time, and the caller must then not write over it, because it may be whole.
    pub fn load_any(path: &Path, limit: Option<u64>) -> Result<Self, StoreError> {
        let cannot_read = |message: String| StoreError::Read { path: path.display().to_string(), message };
        let meta = std::fs::metadata(path).map_err(|e| cannot_read(e.to_string()))?;
        if !meta.is_file() {
            return Err(cannot_read("it is not a store the app reads".to_string()));
        }
        let file = std::fs::File::open(path).map_err(|e| cannot_read(e.to_string()))?;
        Self::read_from(&mut BufReader::new(file), meta.len(), None, None, limit)
    }

    /// Atomically write the store to `path` via a sibling `.tmp` file.
    pub fn save_atomic(&mut self, path: &Path) -> Result<(), StoreError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| StoreError::Io { path: parent.display().to_string(), message: e.to_string() })?;
        }
        let tmp_path = path.with_extension("bin.tmp");
        let tmp_error = |e: std::io::Error| StoreError::Io { path: tmp_path.display().to_string(), message: e.to_string() };
        {
            let mut out = BufWriter::new(std::fs::File::create(&tmp_path).map_err(tmp_error)?);
            self.write_to(&mut out).map_err(tmp_error)?;
            let f = out.into_inner().map_err(|e| tmp_error(e.into_error()))?;
            lcc_sysmem::sync_file(&f, false).map_err(tmp_error)?;
        }
        std::fs::rename(&tmp_path, path).map_err(|e| StoreError::Io { path: path.display().to_string(), message: e.to_string() })?;
        self.dirty = false;
        Ok(())
    }
}

/// Fill `buf` from `input`, stopping early only at the end of the input. Returns how much was filled.
fn read_full<R: Read>(input: &mut R, buf: &mut [u8]) -> Result<usize, StoreError> {
    let mut filled = 0usize;
    while let Some(rest) = buf.get_mut(filled..).filter(|r| !r.is_empty()) {
        match input.read(rest) {
            Ok(0) => break,
            Ok(n) => filled = filled.saturating_add(n),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(StoreError::Read { path: String::new(), message: e.to_string() }),
        }
    }
    Ok(filled)
}

/// The next `N` header bytes; a header that ends early is not a store.
fn read_array<const N: usize, R: Read>(input: &mut R) -> Result<[u8; N], StoreError> {
    let mut buf = [0u8; N];
    if read_full(input, &mut buf)? != N {
        return Err(StoreError::BadMagic);
    }
    Ok(buf)
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset.checked_add(8)?)?;
    let mut b = [0u8; 8];
    b.copy_from_slice(slice);
    Some(u64::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_dimension_limit_is_the_manifests() {
        let limit = u32::try_from(crate::manifest::MAX_EMBED_DIM).unwrap();
        assert_eq!(MAX_EMBED_DIM, limit);
        // The largest embedding the manifest allows is accepted, one more is refused, in memory and from disk.
        let at = Store::new("t", limit).unwrap();
        assert_eq!(Store::decode(&at.encode(), Some("t"), Some(limit)).unwrap().dim(), limit);
        assert_eq!(Store::new("t", limit + 1).err(), Some(StoreError::InvalidDim(limit + 1)));
        let mut bytes = at.encode();
        // An empty store ends with the dimension and the record count (4 bytes each).
        let dim_at = bytes.len() - 8;
        bytes[dim_at..dim_at + 4].copy_from_slice(&(limit + 1).to_le_bytes());
        assert_eq!(Store::decode(&bytes, Some("t"), None).err(), Some(StoreError::InvalidDim(limit + 1)));
    }

    #[test]
    fn roundtrips_searches_and_survives_torn_tail() {
        let tag = "clip-vit-b32-laion2b@74813fbcdc750f23";
        let mut store = Store::new(tag, 4).unwrap();
        let fp1 = fingerprint("photo-1:100:1700000000");
        let fp2 = fingerprint("photo-2:200:1700000001");
        store.insert(10, fp1, vec![1.0, 0.0, 0.0, 0.0]).unwrap();
        store.insert(20, fp2, vec![0.0, 2.0, 0.0, 0.0]).unwrap();
        assert_eq!(store.len(), 2);
        assert!(store.has(10, fp1));
        assert!(!store.has(10, fp2));

        let hits = store.search(&[0.9, 0.1, 0.0, 0.0], 5, 0.0, None).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].photo_id, 10);
        assert!(hits[0].score > 0.99);

        let mut bytes = store.encode();
        bytes.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7]);
        let decoded = Store::decode(&bytes, Some(tag), Some(4)).unwrap();
        assert_eq!(decoded.len(), 2);
        assert!(decoded.has(10, fp1));
        assert!(decoded.has(20, fp2));
    }

    #[test]
    fn rejects_corrupt_and_hostile_store_bytes() {
        assert_eq!(Store::decode(b"NOPE", None, None), Err(StoreError::BadMagic));
        assert_eq!(Store::decode(b"LCME\x02\x00\x00\x00", None, None), Err(StoreError::UnsupportedVersion(2)));

        let tag = "clip@1234";
        let mut store = Store::new(tag, 3).unwrap();
        store.insert(1, 42, vec![1.0, 0.0, 0.0]).unwrap();
        let bytes = store.encode();

        assert!(matches!(Store::decode(&bytes, Some("other@9999"), Some(3)), Err(StoreError::TagMismatch { .. })));
        assert!(matches!(Store::decode(&bytes, Some(tag), Some(512)), Err(StoreError::DimMismatch { expected: 512, found: 3 })));

        let mut nan_bytes = bytes.clone();
        let len = nan_bytes.len();
        nan_bytes[len - 4..len].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(Store::decode(&nan_bytes, Some(tag), Some(3)), Err(StoreError::NonFiniteEmbedding));
    }

    /// Cut anywhere, a store is read as its whole records or refused; nothing panics.
    #[test]
    fn a_store_cut_at_any_byte_is_read_or_refused() {
        let tag = "clip@1234";
        let mut store = Store::new(tag, 3).unwrap();
        store.insert(1, 11, vec![1.0, 0.0, 0.0]).unwrap();
        store.insert(2, 22, vec![0.0, 1.0, 0.0]).unwrap();
        let bytes = store.encode();
        let stride = 16 + 3 * 4;
        let header = bytes.len() - 2 * stride;
        for cut in 0..=bytes.len() {
            let read = Store::decode(&bytes[..cut], Some(tag), Some(3));
            if cut < header {
                assert!(read.is_err(), "cut {cut}");
            } else {
                assert_eq!(read.unwrap().len(), (cut - header) / stride, "cut {cut}");
            }
        }
        // a declared count with nothing behind it costs nothing
        let mut empty = bytes[..header].to_vec();
        empty[header - 4..].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Store::decode(&empty, Some(tag), Some(3)).unwrap().len(), 0);
    }

    fn temp_store(name: &str) -> (lcc_testkit::TempDir, std::path::PathBuf) {
        let dir = lcc_testkit::TempDir::new(name);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ml-embeddings-m.bin");
        (dir, path)
    }

    /// A library on an SMB share (issue #1407) refuses the full flush: the index is still saved.
    #[test]
    fn the_store_is_saved_where_the_full_flush_is_refused() {
        let (_dir, path) = temp_store("ml-store-smb");
        let mut store = Store::new("clip@1234", 3).unwrap();
        store.insert(1, 1, vec![1.0, 0.0, 0.0]).unwrap();
        let _smb = lcc_sysmem::full_sync_unsupported();
        let before = lcc_sysmem::plain_fsyncs_on_this_thread();
        store.save_atomic(&path).unwrap();
        assert_eq!(lcc_sysmem::plain_fsyncs_on_this_thread() - before, 1);
        assert_eq!(Store::load(&path, "clip@1234", 3, None).unwrap().len(), 1);
    }

    #[test]
    fn the_memory_bound_allows_exactly_its_figure() {
        let (_dir, path) = temp_store("ml-store-limit");
        let tag = "clip@1234";
        let mut store = Store::new(tag, 3).unwrap();
        for id in 1..=3u64 {
            store.insert(id, id, vec![1.0, 0.0, 0.0]).unwrap();
        }
        store.save_atomic(&path).unwrap();
        let three = 3 * resident_record_bytes(3);

        assert_eq!(Store::load(&path, tag, 3, Some(three)).unwrap().len(), 3);
        assert_eq!(Store::load(&path, tag, 3, Some(three + 1)).unwrap().len(), 3);
        assert_eq!(Store::load(&path, tag, 3, None).unwrap().len(), 3);
        let refused = Store::load(&path, tag, 3, Some(three - 1));
        assert_eq!(refused, Err(StoreError::OverMachineLimit { records: 3, needed: three, limit: three - 1 }));
        assert!(refused.unwrap_err().to_string().contains("left as it is"));
    }

    #[test]
    fn a_full_store_takes_no_new_photo_but_still_replaces_one() {
        let tag = "clip@1234";
        let mut store = Store::new(tag, 3).unwrap();
        store.set_limit(Some(2 * resident_record_bytes(3)));
        store.insert(1, 1, vec![1.0, 0.0, 0.0]).unwrap();
        assert!(!store.is_full());
        store.insert(2, 2, vec![1.0, 0.0, 0.0]).unwrap();
        assert!(store.is_full());
        assert!(matches!(store.insert(3, 3, vec![1.0, 0.0, 0.0]), Err(StoreError::OverMachineLimit { records: 3, .. })));
        store.insert(2, 9, vec![0.0, 1.0, 0.0]).unwrap();
        assert!(store.has(2, 9));
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn a_missing_or_damaged_file_starts_empty_and_an_unreadable_one_is_an_error() {
        let (dir, path) = temp_store("ml-store-load");
        let tag = "clip@1234";
        assert!(Store::load(&path, tag, 3, None).unwrap().is_empty());
        std::fs::write(&path, b"not a store").unwrap();
        assert!(Store::load(&path, tag, 3, None).unwrap().is_empty());
        std::fs::write(&path, b"").unwrap();
        assert!(Store::load(&path, tag, 3, None).unwrap().is_empty());
        // something that is there and isn't a readable file
        assert!(matches!(Store::load(&dir, tag, 3, None), Err(StoreError::Read { .. })));
    }
}

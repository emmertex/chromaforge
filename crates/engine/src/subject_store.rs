//! The Subject model's selections kept with the library (`<library>/subject-masks/`), one small file per photo and
//! framing ([`lcc_pipeline::auto_mask::SubjectStore`]): an export, a 1:1 view and the next session reuse the selection
//! a preview build or the loupe found instead of running the model again for each photo. On a 261-photo export with a
//! Subject mask preset the model ran once more per photo, 10–38 s each on the processor behind one lock, after the
//! import's previews had found every subject already.
//!
//! A file is `LCSM`, a format version, the grid's width and height (u32 LE) and its `f32` samples (LE), deflated. A
//! file that doesn't read back as that is ignored (the model runs, and the file is written again).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcc_raster::Plane;

const MAGIC: &[u8; 4] = b"LCSM";
const VERSION: u32 = 1;
/// The largest grid a file may hold (the model gives 1024 × 1024).
const MAX_SIDE: usize = 4096;
/// The folder in the library, named for the model whose selections it keeps.
pub const DIR: &str = "subject-masks";
/// The model the selections are of: a file of another model is never read.
const MODEL: &str = "birefnet-lite";

/// The selections kept in a folder.
pub struct DiskStore {
    dir: PathBuf,
}

impl DiskStore {
    pub fn new(dir: PathBuf) -> DiskStore {
        DiskStore { dir }
    }

    fn file(&self, key: u64) -> PathBuf {
        self.dir.join(format!("{MODEL}-{key:016x}.lcsm"))
    }
}

/// `plane` as a file's bytes.
fn encode(plane: &Plane) -> Vec<u8> {
    let mut raw = Vec::with_capacity(plane.data.len().saturating_mul(4));
    for v in &plane.data {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    let packed = miniz_oxide::deflate::compress_to_vec(&raw, 1);
    let mut out = Vec::with_capacity(packed.len() + 16);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&u32::try_from(plane.width).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&u32::try_from(plane.height).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&packed);
    out
}

/// A file's bytes as a plane, if they are one.
fn decode(bytes: &[u8]) -> Option<Plane> {
    let word = |at: usize| bytes.get(at..at.checked_add(4)?).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    if bytes.get(..4)? != MAGIC || word(4)? != VERSION {
        return None;
    }
    let (w, h) = (usize::try_from(word(8)?).ok()?, usize::try_from(word(12)?).ok()?);
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    let n = w.checked_mul(h)?;
    let raw = miniz_oxide::inflate::decompress_to_vec_with_limit(bytes.get(16..)?, n.checked_mul(4)?).ok()?;
    if raw.len() != n.checked_mul(4)? {
        return None;
    }
    let data: Vec<f32> = raw.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
    if data.len() != n || !data.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(Plane { width: w, height: h, data })
}

impl lcc_pipeline::auto_mask::SubjectStore for DiskStore {
    fn get(&self, key: u64) -> Option<Plane> {
        let bytes = std::fs::read(self.file(key)).ok()?;
        let p = decode(&bytes);
        if p.is_none() {
            log::info!("subject masks: {} is damaged; the subject is found again", self.file(key).display());
        }
        p
    }

    fn put(&self, key: u64, plane: &Plane) {
        let path = self.file(key);
        let tmp = path.with_extension("lcsm.part");
        let written =
            std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::write(&tmp, encode(plane))).and_then(|()| std::fs::rename(&tmp, &path));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            log::info!("subject masks: could not keep {}: {e}", path.display());
        }
    }
}

/// Keep the Subject model's selections with the library at `dir` (`None`: a library not on disk, in memory only).
/// Not in the engine's unit tests: their libraries come and go side by side, and the store is one for the process.
pub fn install(dir: Option<&Path>) {
    if cfg!(test) {
        return;
    }
    let store = dir.map(|d| Arc::new(DiskStore::new(d.join(DIR))) as Arc<dyn lcc_pipeline::auto_mask::SubjectStore>);
    lcc_pipeline::auto_mask::set_subject_store(store);
}

#[cfg(test)]
mod tests {
    use lcc_pipeline::auto_mask::SubjectStore;

    use super::*;

    #[test]
    fn a_kept_selection_reads_back_as_it_was() {
        let dir = std::env::temp_dir().join(format!("lcc-subject-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = DiskStore::new(dir.clone());
        let mut p = Plane::new(32, 24);
        for (i, v) in p.data.iter_mut().enumerate() {
            *v = (i % 97) as f32 / 96.0;
        }
        assert!(store.get(7).is_none(), "nothing kept yet");
        store.put(7, &p);
        let back = store.get(7).expect("kept");
        assert_eq!((back.width, back.height), (32, 24));
        assert_eq!(back.data, p.data, "exactly the model's grid");
        // a damaged file is ignored, never trusted
        std::fs::write(store.file(7), b"LCSM\x01\x00\x00\x00garbage").unwrap();
        assert!(store.get(7).is_none());
        let mut huge = encode(&p);
        huge[8..12].copy_from_slice(&100_000u32.to_le_bytes());
        assert!(decode(&huge).is_none(), "a size past the limit");
        assert!(decode(b"").is_none() && decode(b"LCSM").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}

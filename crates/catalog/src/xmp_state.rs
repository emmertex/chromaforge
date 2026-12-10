//! XMP sidecar sync state (`XmpStamp` vs current `xmp_fingerprint()` + `SidecarStat`).
//! `disagrees` flags an unresolved catalog-vs-sidecar mismatch from import (#1312) as `Conflict`.

use serde::{Deserialize, Serialize};

use crate::Photo;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XmpStamp {
    pub fingerprint: u64,
    /// `None` = no sidecar existed at stamp time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<SidecarStat>,
    /// Unresolved catalog-vs-sidecar mismatch (#1312); cleared on next read/write.
    #[serde(default, skip_serializing_if = "is_false")]
    pub disagrees: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarStat {
    pub mtime: i64,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum XmpStatus {
    Unknown,
    InSync,
    ChangedInCatalog,
    ChangedOnDisk,
    Conflict,
}

pub(crate) struct Fnv(pub u64);

impl Fnv {
    pub fn new() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl std::io::Write for Fnv {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for b in buf {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Photo {
    pub fn xmp_fingerprint(&self) -> u64 {
        let mut h = Fnv::new();
        let r = serde_json::to_writer(&mut h, &(self.rating, self.flag, self.label, &self.meta, &self.develop));
        if r.is_err() { 0 } else { h.0 }
    }

    pub fn xmp_stamp_now(&self, file: Option<SidecarStat>) -> XmpStamp {
        XmpStamp { fingerprint: self.xmp_fingerprint(), file, disagrees: false }
    }

    /// Virtual copies have no own sidecar, so always `Unknown`.
    pub fn xmp_status(&self, file_now: Option<SidecarStat>) -> XmpStatus {
        if self.copy_of.is_some() {
            return XmpStatus::Unknown;
        }
        let Some(stamp) = self.xmp else { return XmpStatus::Unknown };
        let catalog = stamp.fingerprint != self.xmp_fingerprint();
        if stamp.disagrees {
            return XmpStatus::Conflict;
        }
        let disk = stamp.file != file_now;
        match (catalog, disk) {
            (false, false) => XmpStatus::InSync,
            (true, false) => XmpStatus::ChangedInCatalog,
            (false, true) => XmpStatus::ChangedOnDisk,
            (true, true) => XmpStatus::Conflict,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PhotoId, Source};

    #[test]
    fn badge_follows_both_sides() {
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00");
        assert_eq!(p.xmp_status(None), XmpStatus::Unknown);
        let st = SidecarStat { mtime: 100, size: 2000 };
        p.xmp = Some(p.xmp_stamp_now(Some(st)));
        assert_eq!(p.xmp_status(Some(st)), XmpStatus::InSync);
        assert_eq!(p.xmp_status(Some(SidecarStat { mtime: 101, size: 2000 })), XmpStatus::ChangedOnDisk);
        assert_eq!(p.xmp_status(None), XmpStatus::ChangedOnDisk);
        p.rating = 3;
        assert_eq!(p.xmp_status(Some(st)), XmpStatus::ChangedInCatalog);
        assert_eq!(p.xmp_status(Some(SidecarStat { mtime: 5, size: 1 })), XmpStatus::Conflict);
        // catalog-only fields don't count
        p.rating = 0;
        p.file_size = 99;
        assert_eq!(p.xmp_status(Some(st)), XmpStatus::InSync);
    }

    /// Issue #1312: a stamp recorded while the sidecar and the library disagreed is a conflict whatever happens on
    /// either side, until a read or write records a new one.
    #[test]
    fn a_disagreeing_stamp_is_a_conflict_until_settled() {
        let mut p = Photo::new(PhotoId(3), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00");
        let st = SidecarStat { mtime: 100, size: 2000 };
        p.xmp = Some(XmpStamp { disagrees: true, ..p.xmp_stamp_now(Some(st)) });
        assert_eq!(p.xmp_status(Some(st)), XmpStatus::Conflict);
        assert_eq!(p.xmp_status(Some(SidecarStat { mtime: 101, size: 2000 })), XmpStatus::Conflict);
        p.rating = 2;
        assert_eq!(p.xmp_status(Some(st)), XmpStatus::Conflict);
        p.xmp = Some(p.xmp_stamp_now(Some(st)));
        assert_eq!(p.xmp_status(Some(st)), XmpStatus::InSync);
        // it round-trips, and an ordinary stamp is stored as before
        let json = serde_json::to_string(&XmpStamp { disagrees: true, ..XmpStamp::default() }).unwrap();
        assert!(json.contains("\"disagrees\":true"), "{json}");
        assert!(!serde_json::to_string(&XmpStamp::default()).unwrap().contains("disagrees"));
        assert!(serde_json::from_str::<XmpStamp>(&json).unwrap().disagrees);
    }

    /// A virtual copy made after a sidecar sync carries the original's stamp; the original's sidecar changing (a
    /// write of its own metadata) must not flag the copy as changed on disk, or an automatic read would put the
    /// original's metadata on the copy.
    #[test]
    fn a_virtual_copy_never_reads_the_originals_sidecar_as_its_own() {
        let mut p = Photo::new(PhotoId(2), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00");
        let st = SidecarStat { mtime: 100, size: 2000 };
        p.xmp = Some(p.xmp_stamp_now(Some(st)));
        p.copy_of = Some(PhotoId(1));
        assert_eq!(p.xmp_status(Some(SidecarStat { mtime: 101, size: 2100 })), XmpStatus::Unknown);
    }
}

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

/// What a sidecar file looks like on disk: modification time in WHOLE seconds, and byte length. The one definition of
/// that identity: the engine (status queries, the write guard) and the grid (badges, the auto-read trigger) all build it
/// through [`SidecarStat::of`] / [`SidecarStat::at`], so two callers can never disagree about whether a sidecar changed.
/// It cannot see an edit that keeps both the second and the length (see the tests).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarStat {
    pub mtime: i64,
    pub size: u64,
}

impl SidecarStat {
    /// The identity of a file from its metadata: the modification time truncated to whole seconds since the Unix epoch
    /// (0 when the file system gives none, or it is before the epoch or out of range), and the length.
    pub fn of(m: &std::fs::Metadata) -> SidecarStat {
        let mtime =
            m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).and_then(|d| i64::try_from(d.as_secs()).ok()).unwrap_or(0);
        SidecarStat { mtime, size: m.len() }
    }

    /// [`SidecarStat::of`] the file at `path` (links followed), `None` when it can't be statted.
    pub fn at(path: &std::path::Path) -> Option<SidecarStat> {
        std::fs::metadata(path).ok().map(|m| SidecarStat::of(&m))
    }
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

    /// Whole seconds and length are the whole identity (issue #1589's guard and the grid badge both go by it): pinned at
    /// the second boundary, since `<` against `<=` on the truncation is contract. A rewrite that keeps the length within
    /// the same second is NOT seen: a known limit of the pair (no sub-second time, no content hash), kept visible here so
    /// that giving the stamp more to compare is a decision and not an accident.
    #[test]
    fn a_sidecars_identity_is_its_whole_second_and_its_length() {
        use std::time::{Duration, UNIX_EPOCH};
        let d = std::env::temp_dir().join(format!("lc-xmp-state-stat-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a.xmp");
        let at = |secs: f64, body: &[u8]| {
            std::fs::write(&f, body).unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs_f64(secs)).unwrap();
            SidecarStat::at(&f).unwrap()
        };
        // the fractions below only mean something where the file system keeps them (not FAT/exFAT/HFS+ with 1-2 s steps)
        at(1000.5, b"x");
        let kept = std::fs::metadata(&f).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.subsec_millis());
        if kept != Some(500) {
            let _ = std::fs::remove_dir_all(&d);
            lcc_testkit::skip!(System, "this file system doesn't keep sub-second modification times");
            return;
        }
        let base = at(1000.0, b"rating 3");
        assert_eq!(base, SidecarStat { mtime: 1000, size: 8 });
        // just below the next second: still the same second
        assert_eq!(at(1000.999, b"rating 3"), base);
        // the next second, and one before: different
        assert_ne!(at(1001.0, b"rating 3"), base);
        assert_ne!(at(999.999, b"rating 3"), base);
        // another app's edit of the same length within the same second (rating 3 -> 5) is not told from ours
        assert_eq!(at(1000.5, b"rating 5"), base, "known limit: same second, same length");
        // a different length is
        assert_ne!(at(1000.0, b"rating 55"), base);
        // a file that isn't there has no identity
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(SidecarStat::at(&f), None);
    }

    /// A modification time before the epoch reads as 0 (the same value as a file stamped at the epoch itself, and as a
    /// file system that gives none): pinned so that a change to that fallback is seen, not silent.
    #[test]
    fn a_modification_time_before_the_epoch_reads_as_zero() {
        use std::time::{Duration, UNIX_EPOCH};
        let d = std::env::temp_dir().join(format!("lc-xmp-state-pre-epoch-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a.xmp");
        std::fs::write(&f, b"rating 3").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
        let (before, at_epoch, after) = (UNIX_EPOCH - Duration::from_secs(1), UNIX_EPOCH, UNIX_EPOCH + Duration::from_secs(1));
        let stat_with = |t: std::time::SystemTime| file.set_modified(t).ok().and_then(|()| SidecarStat::at(&f));
        let (b, e, a) = (stat_with(before), stat_with(at_epoch), stat_with(after));
        let _ = std::fs::remove_dir_all(&d);
        let (Some(b), Some(e), Some(a)) = (b, e, a) else {
            lcc_testkit::skip!(System, "this file system can't hold a modification time at or before the epoch");
            return;
        };
        assert_eq!((b.mtime, e.mtime, a.mtime), (0, 0, 1), "one second before the epoch is 0, the epoch is 0, one second after is 1");
    }

    /// The fingerprint a stamp stores is FNV-1a over the JSON of (rating, flag, label, meta, develop). A stamp stored by an
    /// older build must still equal the recomputed one after an upgrade, or every stamped photo shows "changed in the
    /// catalog" (and, with auto-write on, has its sidecar rewritten). This pins the value for a fixed photo: if it fails
    /// after a change to how those types serialise, the stored fingerprints of every library change with it, and that
    /// needs a deliberate decision (a stamp version, or a migration), not a new constant.
    #[test]
    fn the_fingerprint_of_a_fixed_photo_is_pinned() {
        let mut p = Photo::new(PhotoId(5), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00");
        // (the process the values were pinned under: a new photo takes the latest, and a new process changes the
        // settings of new photos, not the stored ones a stamp was made of)
        std::sync::Arc::make_mut(&mut p.develop).process = lcc_develop::Process::V13.version();
        assert_eq!(p.xmp_fingerprint(), GOLDEN_BARE, "a bare photo");
        p.rating = 3;
        p.flag = crate::Flag::Pick;
        p.label = Some(crate::ColorLabel::Red);
        p.meta.title = "Dune & sky".into();
        p.meta.keywords = vec!["desert".into(), "red".into()];
        std::sync::Arc::make_mut(&mut p.develop).light.exposure = 0.75;
        assert_eq!(p.xmp_fingerprint(), GOLDEN_EDITED, "an edited photo");
        // what it does not cover: file facts of the catalog
        p.file_size = 123;
        assert_eq!(p.xmp_fingerprint(), GOLDEN_EDITED);
    }
    const GOLDEN_BARE: u64 = 8949740005528431213;
    const GOLDEN_EDITED: u64 = 12100841911654070788;
}

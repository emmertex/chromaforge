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
    /// The rule `fingerprint` was made by ([`Photo::xmp_fingerprint_by`]); a stamp is compared by its own rule. 0 in a
    /// stamp from before format 34.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rule: u8,
    /// Which properties the sidecar stated when the library was last in step with it, one bit each (the engine's table
    /// of them). One stated then and gone now was cleared by another app. 0: not known.
    #[serde(default, skip_serializing_if = "is_zero_bits")]
    pub stated: u32,
    /// Which sidecar file `stated` was read from or written to ([`XmpStamp::sidecar_key`]; 0: none). Another file, say
    /// a full-name sidecar that appears beside the one the library read, says nothing about what was removed.
    #[serde(default, skip_serializing_if = "is_zero_bits")]
    pub stated_in: u32,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(v: &u8) -> bool {
    *v == 0
}

fn is_zero_bits(v: &u32) -> bool {
    *v == 0
}

impl XmpStamp {
    /// The sidecar at `path`, by its name without regard to letter case (never 0): a photo that moves or is relinked
    /// keeps the name, another naming scheme's file does not.
    pub fn sidecar_key(path: &std::path::Path) -> u32 {
        let mut h = Fnv::new();
        // (the hasher takes every byte: there is no error to see)
        let _ = std::io::Write::write_all(&mut h, path.file_name().unwrap_or_default().to_string_lossy().to_lowercase().as_bytes());
        u32::try_from(h.0 >> 32).unwrap_or(1).max(1)
    }
}

/// The fingerprint rule new stamps are made by.
pub const FINGERPRINT_RULE: u8 = 1;

/// What a sidecar file looks like on disk: modification time (whole seconds, and the nanoseconds past them where the
/// file system keeps them) and byte length. The one definition of that identity: the engine (status queries, the write
/// guard) and the grid (badges, the auto-read trigger) all build it through [`SidecarStat::of`] / [`SidecarStat::at`]
/// and compare it with [`SidecarStat::same_file`], so two callers can never disagree about whether a sidecar changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarStat {
    pub mtime: i64,
    pub size: u64,
    /// 0 where the file system keeps none, and in a stamp from before format 34.
    #[serde(default, skip_serializing_if = "is_zero_bits")]
    pub nanos: u32,
}

impl SidecarStat {
    /// The identity of a file from its metadata: the modification time since the Unix epoch (0 when the file system
    /// gives none, or it is before the epoch or out of range), and the length.
    pub fn of(m: &std::fs::Metadata) -> SidecarStat {
        let since = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        let (mtime, nanos) = since.and_then(|d| Some((i64::try_from(d.as_secs()).ok()?, d.subsec_nanos()))).unwrap_or_default();
        SidecarStat { mtime, size: m.len(), nanos }
    }

    /// Whether two identities are of one unchanged file: the same second and length, and the same nanoseconds where
    /// both have them (one taken before they were recorded, or on a file system without them, has 0). A copy on a file
    /// system with a coarser clock is the same file: one time is then the other cut to 100 ns (NTFS), 1 us (network
    /// shares), 1 ms or 10 ms (exFAT).
    pub fn same_file(self, other: SidecarStat) -> bool {
        let (a, b) = (self.nanos, other.nanos);
        let cut = |coarse: u32, fine: u32| [100u32, 1_000, 1_000_000, 10_000_000].iter().any(|&step| fine - fine % step == coarse);
        self.mtime == other.mtime && self.size == other.size && (a == 0 || b == 0 || a == b || cut(a, b) || cut(b, a))
    }

    /// [`SidecarStat::same_file`] where either side may be no file.
    pub fn same(a: Option<SidecarStat>, b: Option<SidecarStat>) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => a.same_file(b),
            (a, b) => a.is_none() && b.is_none(),
        }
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

/// Past this depth a value is not read: the fingerprinted types are far shallower.
const MAX_JSON_DEPTH: u32 = 256;

/// The index past the string that starts at `at` in compact JSON.
fn string_end(json: &[u8], at: usize) -> Option<usize> {
    let mut i = at.checked_add(1)?;
    loop {
        match *json.get(i)? {
            b'"' => return i.checked_add(1),
            b'\\' => i = i.checked_add(2)?,
            _ => i = i.checked_add(1)?,
        }
    }
}

/// Copies the value at `at` of compact JSON (as `serde_json` writes it) to `out`, leaving out every object member that
/// says nothing (null, an empty string, an empty list), so a field a later version adds that way leaves every
/// fingerprint as it was. `false`, zero and an object are kept: each can be a setting that differs from the default (a
/// correction turned off, a position at `0, 0`), so a later field of that kind is left out of the JSON at its default
/// (`skip_serializing_if`). Returns the index past the value and whether it says nothing. `None`: not such JSON.
fn copy_canonical(json: &[u8], at: usize, depth: u32, out: &mut Vec<u8>) -> Option<(usize, bool)> {
    if depth > MAX_JSON_DEPTH {
        return None;
    }
    match *json.get(at)? {
        open @ (b'{' | b'[') => {
            let (object, close) = if open == b'{' { (true, b'}') } else { (false, b']') };
            out.push(open);
            let mut i = at.checked_add(1)?;
            // (an object is never nothing: it being there says it is set)
            let mut nothing = !object;
            loop {
                match *json.get(i)? {
                    c if c == close => break,
                    b',' => {
                        i = i.checked_add(1)?;
                        continue;
                    }
                    _ => {}
                }
                let member = out.len();
                if object {
                    let key_end = string_end(json, i)?;
                    out.extend_from_slice(json.get(i..key_end)?);
                    out.push(b':');
                    i = key_end.checked_add(1)?;
                }
                let (next, empty) = copy_canonical(json, i, depth.saturating_add(1), out)?;
                i = next;
                if object && empty {
                    out.truncate(member);
                } else {
                    out.push(b',');
                    // (an element of a list counts: the list says how many there are)
                    nothing = false;
                }
            }
            out.push(close);
            Some((i.checked_add(1)?, nothing))
        }
        b'"' => {
            let end = string_end(json, at)?;
            out.extend_from_slice(json.get(at..end)?);
            Some((end, end.saturating_sub(at) == 2))
        }
        _ => {
            let rest = json.get(at..)?;
            let len = rest.iter().position(|c| matches!(c, b',' | b'}' | b']')).unwrap_or(rest.len());
            let scalar = rest.get(..len)?;
            out.extend_from_slice(scalar);
            Some((at.checked_add(len)?, scalar == b"null"))
        }
    }
}

/// The canonical form of compact JSON ([`copy_canonical`]).
fn canonical(json: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(json.len());
    copy_canonical(json, 0, 0, &mut out)?;
    Some(out)
}

impl Photo {
    /// The fingerprint of what this photo puts in a sidecar, by the current rule ([`FINGERPRINT_RULE`]).
    pub fn xmp_fingerprint(&self) -> u64 {
        self.xmp_fingerprint_by(FINGERPRINT_RULE)
    }

    /// The fingerprint by rule `rule`; 0 when it can't be made. Rule 0 (stamps from before format 34) is FNV-1a over
    /// the JSON of (rating, flag, label, meta, develop) as serde writes it. Rule 1 covers the stated capture time and a
    /// clip's trim and poster too, and leaves out members that say nothing ([`copy_canonical`]).
    pub fn xmp_fingerprint_by(&self, rule: u8) -> u64 {
        use std::io::Write as _;
        let mut h = Fnv::new();
        let made = if rule == 0 {
            serde_json::to_writer(&mut h, &(self.rating, self.flag, self.label, &self.meta, &self.develop)).is_ok()
        } else {
            let video = self.video.as_ref().map(|v| (v.trim_in, v.trim_out, v.poster_time)).filter(|v| *v != (0.0, None, None));
            let carried = (self.rating, self.flag, self.label, &self.meta, &self.develop, self.captured_stated(), video);
            serde_json::to_vec(&carried).ok().and_then(|json| canonical(&json)).is_some_and(|c| h.write_all(&c).is_ok())
        };
        if made { h.0 } else { 0 }
    }

    /// Whether what this photo puts in a sidecar has changed since `stamp` was made, by the stamp's own rule.
    pub fn xmp_changed_since(&self, stamp: &XmpStamp) -> bool {
        stamp.fingerprint != self.xmp_fingerprint_by(stamp.rule)
    }

    pub fn xmp_stamp_now(&self, file: Option<SidecarStat>) -> XmpStamp {
        XmpStamp { fingerprint: self.xmp_fingerprint(), file, disagrees: false, rule: FINGERPRINT_RULE, stated: 0, stated_in: 0 }
    }

    /// Virtual copies have no own sidecar, so always `Unknown`.
    pub fn xmp_status(&self, file_now: Option<SidecarStat>) -> XmpStatus {
        if self.copy_of.is_some() {
            return XmpStatus::Unknown;
        }
        let Some(stamp) = self.xmp else { return XmpStatus::Unknown };
        let catalog = self.xmp_changed_since(&stamp);
        if stamp.disagrees {
            return XmpStatus::Conflict;
        }
        let disk = !SidecarStat::same(stamp.file, file_now);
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

    /// Zero, off and `0, 0` are settings, not the lack of one: a change to any of them is a change.
    #[test]
    fn a_setting_at_zero_or_off_is_a_change() {
        let p = Photo::new(PhotoId(2), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00");
        let mut off = p.clone();
        std::sync::Arc::make_mut(&mut off.develop).sensor.pixel_fix = 0.0;
        assert_ne!(off.xmp_fingerprint(), p.xmp_fingerprint(), "hot pixel removal turned off");
        let mut none = p.clone();
        std::sync::Arc::make_mut(&mut none.develop).optics.vignetting_calibration_amount = 0.0;
        assert_ne!(none.xmp_fingerprint(), p.xmp_fingerprint(), "a correction taken to nothing");
        let mut there = p.clone();
        there.meta.gps = Some((0.0, 0.0));
        assert_ne!(there.xmp_fingerprint(), p.xmp_fingerprint(), "a position at 0, 0");
    }

    #[test]
    fn badge_follows_both_sides() {
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00");
        assert_eq!(p.xmp_status(None), XmpStatus::Unknown);
        let st = SidecarStat { mtime: 100, size: 2000, nanos: 0 };
        p.xmp = Some(p.xmp_stamp_now(Some(st)));
        assert_eq!(p.xmp_status(Some(st)), XmpStatus::InSync);
        assert_eq!(p.xmp_status(Some(SidecarStat { mtime: 101, size: 2000, nanos: 0 })), XmpStatus::ChangedOnDisk);
        assert_eq!(p.xmp_status(None), XmpStatus::ChangedOnDisk);
        p.rating = 3;
        assert_eq!(p.xmp_status(Some(st)), XmpStatus::ChangedInCatalog);
        assert_eq!(p.xmp_status(Some(SidecarStat { mtime: 5, size: 1, nanos: 0 })), XmpStatus::Conflict);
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
        let st = SidecarStat { mtime: 100, size: 2000, nanos: 0 };
        p.xmp = Some(XmpStamp { disagrees: true, ..p.xmp_stamp_now(Some(st)) });
        assert_eq!(p.xmp_status(Some(st)), XmpStatus::Conflict);
        assert_eq!(p.xmp_status(Some(SidecarStat { mtime: 101, size: 2000, nanos: 0 })), XmpStatus::Conflict);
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
        let st = SidecarStat { mtime: 100, size: 2000, nanos: 0 };
        p.xmp = Some(p.xmp_stamp_now(Some(st)));
        p.copy_of = Some(PhotoId(1));
        assert_eq!(p.xmp_status(Some(SidecarStat { mtime: 101, size: 2100, nanos: 0 })), XmpStatus::Unknown);
    }

    /// A copy whose file system keeps a coarser clock is the same file; a time that is not a cut of the other is not.
    #[test]
    fn a_time_cut_to_a_coarser_clock_is_the_same_file() {
        let at = |nanos| SidecarStat { mtime: 100, size: 2000, nanos };
        let fine = at(123_456_789);
        for coarse in [123_456_700, 123_456_000, 123_000_000, 120_000_000] {
            assert!(fine.same_file(at(coarse)) && at(coarse).same_file(fine), "{coarse}");
        }
        for other in [123_456_800, 123_457_000, 124_000_000, 130_000_000, 123_456_788] {
            assert!(!fine.same_file(at(other)), "{other}");
        }
    }

    /// The second, the nanoseconds and the length are the identity (issue #1589's guard and the grid badge both go by
    /// it). A side without nanoseconds (a stamp from before they were recorded) is compared by the second and length.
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
        let base = at(1000.25, b"rating 3");
        assert_eq!(base, SidecarStat { mtime: 1000, size: 8, nanos: 250_000_000 });
        assert!(base.same_file(at(1000.25, b"rating 5")), "known limit: same time, same length");
        // another app's edit of the same length within the same second is told apart
        assert!(!base.same_file(at(1000.5, b"rating 5")));
        assert!(!base.same_file(at(1001.25, b"rating 3")), "another second");
        assert!(!base.same_file(at(1000.25, b"rating 55")), "another length");
        // a stamp without nanoseconds matches any of its second
        let old = SidecarStat { nanos: 0, ..base };
        assert!(old.same_file(at(1000.999, b"rating 3")) && at(1000.999, b"rating 3").same_file(old));
        assert!(!old.same_file(at(1001.0, b"rating 3")));
        assert!(SidecarStat::same(None, None) && !SidecarStat::same(Some(base), None) && !SidecarStat::same(None, Some(base)));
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

    /// Stamps stored by older builds are compared by the rule that made them, so both rules' values are pinned for a
    /// fixed photo: if one fails after a change to how those types serialise, stored fingerprints of every library change
    /// with it, and that needs a new rule, not a new constant.
    #[test]
    fn the_fingerprint_of_a_fixed_photo_is_pinned() {
        let mut p = Photo::new(PhotoId(5), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00");
        // (the process the values were pinned under: a new photo takes the latest, and a new process changes the
        // settings of new photos, not the stored ones a stamp was made of)
        std::sync::Arc::make_mut(&mut p.develop).process = lcc_develop::Process::V13.version();
        assert_eq!(p.xmp_fingerprint_by(0), GOLDEN_BARE, "a bare photo");
        assert_eq!(p.xmp_fingerprint_by(1), GOLDEN_1_BARE, "a bare photo");
        p.rating = 3;
        p.flag = crate::Flag::Pick;
        p.label = Some(crate::ColorLabel::Red);
        p.meta.title = "Dune & sky".into();
        p.meta.keywords = vec!["desert".into(), "red".into()];
        std::sync::Arc::make_mut(&mut p.develop).light.exposure = 0.75;
        assert_eq!(p.xmp_fingerprint_by(0), GOLDEN_EDITED, "an edited photo");
        assert_eq!(p.xmp_fingerprint_by(1), GOLDEN_1_EDITED, "an edited photo");
        assert_eq!(p.xmp_fingerprint(), GOLDEN_1_EDITED, "the current rule");
        // what neither covers: file facts of the catalog
        p.file_size = 123;
        assert_eq!(p.xmp_fingerprint(), GOLDEN_1_EDITED);
        // a capture time set here is covered by rule 1 only
        p.captured = Some("2020-01-02T03:04:05".into());
        assert_eq!(p.xmp_fingerprint_by(0), GOLDEN_EDITED);
        assert_ne!(p.xmp_fingerprint(), GOLDEN_1_EDITED);
        // the file's date standing in for one is not stated, so it is not covered
        p.captured_fallback = p.captured.clone();
        assert_eq!(p.xmp_fingerprint(), GOLDEN_1_EDITED);
    }
    const GOLDEN_BARE: u64 = 8949740005528431213;
    const GOLDEN_EDITED: u64 = 12100841911654070788;
    const GOLDEN_1_BARE: u64 = 5039366237617173619;
    const GOLDEN_1_EDITED: u64 = 12209854726740107458;

    /// A stamp is compared by its own rule, and a member at nothing is the same as one not there.
    #[test]
    fn an_old_stamp_still_reads_as_in_step() {
        let mut p = Photo::new(PhotoId(6), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00");
        p.captured = Some("2020-01-02T03:04:05".into());
        let st = SidecarStat { mtime: 100, size: 2000, nanos: 7 };
        let old: XmpStamp = serde_json::from_value(serde_json::json!({
            "fingerprint": p.xmp_fingerprint_by(0), "file": {"mtime": 100, "size": 2000}
        }))
        .unwrap();
        assert_eq!((old.rule, old.stated), (0, 0));
        p.xmp = Some(old);
        assert_eq!(p.xmp_status(Some(st)), XmpStatus::InSync);
        let form = |json: &str| String::from_utf8(canonical(json.as_bytes()).unwrap()).unwrap();
        let bare = form(r#"{"a":1,"s":"x}\",y","l":[0,null]}"#);
        assert_eq!(form(r#"{"a":1,"b":null,"c":"","d":[],"s":"x}\",y","l":[0,null]}"#), bare);
        for said in [r#""f":false"#, r#""f":0"#, r#""f":0.0"#, r#""f":{}"#, r#""f":{"g":null}"#] {
            assert_ne!(form(&format!(r#"{{"a":1,{said},"s":"x}}\",y","l":[0,null]}}"#)), bare, "{said}");
        }
        assert_eq!(bare, r#"{"a":1,"s":"x}\",y","l":[0,null,],}"#);
        assert_ne!(form(r#"{"a":2,"s":"x}\",y","l":[0,null]}"#), bare);
        // cut off or nested past the bound: no form, never a panic
        for bad in ["", "{", "{\"a\"", "[\"", "\"\\", "{\"a\":"] {
            assert_eq!(canonical(bad.as_bytes()), None, "{bad:?}");
        }
        assert_eq!(canonical("[".repeat(100_000).as_bytes()), None);
    }
}

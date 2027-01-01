//! Embedded-metadata sync state (issue #2258): what the catalog and an image file's own metadata said when they
//! last agreed, per category, so a later look can tell which side moved. Separate from the sidecar stamp
//! ([`crate::xmp_state`]). Nothing here reads a file or a clock.
//!
//! Each side is only ever compared with its own baseline: a print (a hash of one category's canonical value) of the
//! catalog against the catalog's print at the baseline, a print of the file against the file's. The two sides are
//! compared with each other only as values ([`EmbeddedSnapshot::same`]), while both are in hand.

use std::io::Write as _;

use serde::{Deserialize, Serialize};

use crate::xmp_state::Fnv;
use crate::{Catalog, Flag, Photo, Source};

/// The categories, by index: a category's index is its bit in a mask and its place in [`EmbeddedPrints`].
pub const EMBEDDED_CATEGORIES: [&str; 10] = ["rating", "label", "pick", "title", "caption", "keywords", "people", "creator", "copyright", "gps"];
pub const RATING: usize = 0;
pub const LABEL: usize = 1;
pub const PICK: usize = 2;
pub const TITLE: usize = 3;
pub const CAPTION: usize = 4;
pub const KEYWORDS: usize = 5;
pub const PEOPLE: usize = 6;
pub const CREATOR: usize = 7;
pub const COPYRIGHT: usize = 8;
pub const GPS: usize = 9;
/// Every category's bit.
pub const EMBEDDED_ALL: u16 = 0x03ff;
/// One print per category, by index. A print is never 0: 0 stands for "none recorded".
pub type EmbeddedPrints = [u64; 10];

/// Positions closer than this on both axes, in degrees, are the same position (files store fewer digits).
const GPS_TOLERANCE: f64 = 2.0e-6;

/// One side's values of the ten categories, canonical (see [`EmbeddedSnapshot::canonical`]). Unstated and empty are
/// the same value.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EmbeddedSnapshot {
    pub rating: u8,
    pub pick: Flag,
    pub label: String,
    pub title: String,
    pub caption: String,
    pub keywords: Vec<String>,
    pub people: Vec<String>,
    pub creator: String,
    pub copyright: String,
    pub copyright_marked: Option<bool>,
    pub gps: Option<(f64, f64)>,
}

/// Why a file's metadata could not be read or written, kept with the photo's stamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EmbeddedProblem {
    Missing,
    Unreadable,
    ExtendedXmp,
    MultiPicture,
    TrailingData,
    SignedContent,
    Linked,
    ReadOnly,
    TooLarge,
    Held,
}

/// How one category stands against the baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddedCategoryState {
    Same,
    CatalogNewer,
    FileNewer,
    Conflict,
    Unknown,
}

/// How a photo stands against its file's own metadata, over the enabled categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddedState {
    InSync,
    CatalogNewer,
    FileNewer,
    Conflict,
    Unknown,
    Unsupported,
    Missing,
    Unreadable,
}

/// The baseline of one photo: what each side said when they last agreed, and what the file said when last read.
/// Any of the lists may be shorter or longer than the categories (an older or newer build, a damaged catalog): a
/// missing entry reads as 0, an extra one is ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EmbeddedStamp {
    /// Catalog print per category at the baseline (0 or absent: none).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub catalog: Vec<u64>,
    /// File print per category at the baseline (0 or absent: the file was not yet seen to agree; a provisional
    /// baseline).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub file: Vec<u64>,
    /// File print per category at the last read (empty, or 0: as `file`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub seen: Vec<u64>,
    /// Why the last read or write was refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<EmbeddedProblem>,
    /// [`embedded_fold`] of the catalog prints for which a write left something unwritten for a standing reason
    /// (0: none), or the mark of a detached record ([`EmbeddedStamp::detached`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub refused: u64,
}

/// The `refused` of a detached record ([`EmbeddedStamp::detached`]); no fold of prints is taken for it.
const DETACHED: u64 = u64::MAX;

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// Entry `c` of a stored list, 0 when the list is too short.
fn at(v: &[u64], c: usize) -> u64 {
    v.get(c).copied().unwrap_or(0)
}

/// Whether category `c` is in `mask` (a category past the mask's bits is not).
fn enabled(mask: u16, c: usize) -> bool {
    u32::try_from(c).ok().and_then(|shift| 1u16.checked_shl(shift)).is_some_and(|bit| mask & bit != 0)
}

/// A text as it is compared: trimmed, with LF line ends.
fn text(s: &str) -> String {
    s.trim().replace("\r\n", "\n").replace('\r', "\n")
}

/// A position both of whose coordinates are numbers.
fn position(gps: Option<(f64, f64)>) -> Option<(f64, f64)> {
    gps.filter(|(lat, lon)| lat.is_finite() && lon.is_finite())
}

/// The print of category `c`'s value, given as its parts (never 0).
fn print(c: usize, parts: &[&[u8]]) -> u64 {
    let mut h = Fnv::new();
    let _ = h.write_all(&[u8::try_from(c).unwrap_or(u8::MAX)]);
    for p in parts {
        let _ = h.write_all(p);
        let _ = h.write_all(&[0x1e]);
    }
    h.0.max(1)
}

/// The named regions of a photo as `kind␟name` (a unit separator between them), sorted (a multiset): unnamed
/// detections and boxes never count.
pub fn people_of(regions: &[lcc_meta::Region]) -> Vec<String> {
    let mut out: Vec<String> = regions
        .iter()
        .filter_map(|r| {
            let name = r.name.as_deref().map(str::trim).filter(|n| !n.is_empty())?;
            let kind = match &r.kind {
                lcc_meta::RegionKind::Face => "face",
                lcc_meta::RegionKind::Pet => "pet",
                lcc_meta::RegionKind::Other(k) => k.as_str(),
                _ => "region",
            };
            Some(format!("{kind}\u{1f}{name}"))
        })
        .collect();
    out.sort();
    out
}

/// One number for the enabled categories' prints (never 0).
pub fn embedded_fold(prints: &EmbeddedPrints, mask: u16) -> u64 {
    let mut h = Fnv::new();
    for (c, p) in prints.iter().enumerate() {
        if enabled(mask, c) {
            let _ = h.write_all(&p.to_le_bytes());
        }
    }
    h.0.max(1)
}

impl EmbeddedSnapshot {
    /// The catalog's side. `label_name` is the label's name in the catalog's label set.
    pub fn of(p: &Photo, label_name: Option<&str>) -> EmbeddedSnapshot {
        // as a file would hand them back: every level stated, then read as the paths they came from
        let kw = crate::keywords::to_file(&p.meta.keywords);
        EmbeddedSnapshot {
            rating: p.rating,
            pick: p.flag,
            label: label_name.unwrap_or_default().to_string(),
            title: p.meta.title.clone(),
            caption: p.meta.caption.clone(),
            keywords: crate::keywords::from_file(&kw.flat, &kw.hierarchical),
            people: people_of(&p.meta.regions),
            creator: p.meta.creator.clone(),
            copyright: p.meta.copyright.clone(),
            copyright_marked: p.meta.copyright_status.marked(),
            gps: p.meta.gps,
        }
        .canonical()
    }

    /// rating ≤ 5; label trimmed and lower-cased; texts trimmed with LF line ends; keywords
    /// [`crate::keywords::clean`] + lower-case, sorted, deduplicated; people sorted; a non-finite position is none.
    pub fn canonical(mut self) -> EmbeddedSnapshot {
        self.rating = self.rating.min(5);
        self.label = self.label.trim().to_lowercase();
        self.title = text(&self.title);
        self.caption = text(&self.caption);
        self.creator = text(&self.creator);
        self.copyright = text(&self.copyright);
        let mut keywords: Vec<String> = self.keywords.iter().map(|k| crate::keywords::clean(k).to_lowercase()).filter(|k| !k.is_empty()).collect();
        keywords.sort();
        keywords.dedup();
        self.keywords = keywords;
        self.people.sort();
        self.gps = position(self.gps);
        self
    }

    /// Per category, in index order. Two snapshots with the same canonical value of a category have the same print
    /// for it (a position is taken to seven decimals).
    pub fn prints(&self) -> EmbeddedPrints {
        let rating = [self.rating.min(5)];
        let pick: [u8; 1] = match self.pick {
            Flag::None => [0],
            Flag::Pick => [1],
            Flag::Reject => [2],
        };
        let marked: &[u8] = match self.copyright_marked {
            None => b"".as_slice(),
            Some(true) => b"1".as_slice(),
            Some(false) => b"0".as_slice(),
        };
        // (a float cast saturates; a position is within ±180 anyway)
        let gps =
            position(self.gps).map(|(lat, lon)| format!("{},{}", (lat * 1.0e7).round() as i64, (lon * 1.0e7).round() as i64)).unwrap_or_default();
        let keywords: Vec<&[u8]> = self.keywords.iter().map(String::as_bytes).collect();
        let people: Vec<&[u8]> = self.people.iter().map(String::as_bytes).collect();
        [
            print(RATING, &[rating.as_slice()]),
            print(LABEL, &[self.label.as_bytes()]),
            print(PICK, &[pick.as_slice()]),
            print(TITLE, &[self.title.as_bytes()]),
            print(CAPTION, &[self.caption.as_bytes()]),
            print(KEYWORDS, &keywords),
            print(PEOPLE, &people),
            print(CREATOR, &[self.creator.as_bytes()]),
            print(COPYRIGHT, &[self.copyright.as_bytes(), marked]),
            print(GPS, &[gps.as_bytes()]),
        ]
    }

    /// Equal on category `c`; positions within 2.0e-6 degrees; an unknown `c` is equal.
    pub fn same(&self, other: &EmbeddedSnapshot, c: usize) -> bool {
        match c {
            RATING => self.rating.min(5) == other.rating.min(5),
            LABEL => self.label == other.label,
            PICK => self.pick == other.pick,
            TITLE => self.title == other.title,
            CAPTION => self.caption == other.caption,
            KEYWORDS => self.keywords == other.keywords,
            PEOPLE => self.people == other.people,
            CREATOR => self.creator == other.creator,
            COPYRIGHT => self.copyright == other.copyright && self.copyright_marked == other.copyright_marked,
            GPS => match (position(self.gps), position(other.gps)) {
                (None, None) => true,
                (Some(a), Some(b)) => (a.0 - b.0).abs() <= GPS_TOLERANCE && (a.1 - b.1).abs() <= GPS_TOLERANCE,
                _ => false,
            },
            _ => true,
        }
    }

    /// Nothing stated for category `c` (rating 0, no flag, empty text or list, no position). An unknown `c` states
    /// nothing.
    pub fn is_empty(&self, c: usize) -> bool {
        match c {
            RATING => self.rating == 0,
            LABEL => self.label.is_empty(),
            PICK => self.pick == Flag::None,
            TITLE => self.title.is_empty(),
            CAPTION => self.caption.is_empty(),
            KEYWORDS => self.keywords.is_empty(),
            PEOPLE => self.people.is_empty(),
            CREATOR => self.creator.is_empty(),
            COPYRIGHT => self.copyright.is_empty() && self.copyright_marked.is_none(),
            GPS => position(self.gps).is_none(),
            _ => true,
        }
    }
}

impl EmbeddedProblem {
    /// The name it is stored and reported by.
    pub fn key(self) -> &'static str {
        match self {
            EmbeddedProblem::Missing => "missing",
            EmbeddedProblem::Unreadable => "unreadable",
            EmbeddedProblem::ExtendedXmp => "extendedXmp",
            EmbeddedProblem::MultiPicture => "multiPicture",
            EmbeddedProblem::TrailingData => "trailingData",
            EmbeddedProblem::SignedContent => "signedContent",
            EmbeddedProblem::Linked => "linked",
            EmbeddedProblem::ReadOnly => "readOnly",
            EmbeddedProblem::TooLarge => "tooLarge",
            EmbeddedProblem::Held => "held",
        }
    }
}

impl EmbeddedState {
    /// The name it is reported and filtered by.
    pub fn key(self) -> &'static str {
        match self {
            EmbeddedState::InSync => "inSync",
            EmbeddedState::CatalogNewer => "catalogNewer",
            EmbeddedState::FileNewer => "fileNewer",
            EmbeddedState::Conflict => "conflict",
            EmbeddedState::Unknown => "unknown",
            EmbeddedState::Unsupported => "unsupported",
            EmbeddedState::Missing => "missing",
            EmbeddedState::Unreadable => "unreadable",
        }
    }
}

impl EmbeddedStamp {
    /// A catalog-only baseline: `catalog` = prints, everything else empty.
    pub fn provisional(catalog_now: &EmbeddedPrints) -> EmbeddedStamp {
        EmbeddedStamp { catalog: catalog_now.to_vec(), ..EmbeddedStamp::default() }
    }

    /// The stamp after the file was read. Per category: sides equal now → both baselines are today's prints; else a
    /// provisional baseline whose print equals the file's becomes real (`file` = the file's print); else the old
    /// baselines stay. `seen` = the file's prints (stored empty when equal to `file`). `problem` is cleared, `refused`
    /// kept.
    pub fn observed(old: Option<&EmbeddedStamp>, catalog: &EmbeddedSnapshot, file: &EmbeddedSnapshot) -> EmbeddedStamp {
        EmbeddedStamp::observed_named(old, catalog, file, None)
    }

    /// [`EmbeddedStamp::observed`] where the file's label text stands for a colour the catalog calls `label_name` (a
    /// file saying "Red" under a label set that names red "Urgent"): a catalog that has that name, or had it at its
    /// provisional baseline, agreed with the file, whose text stays its half of the baseline. A category with both
    /// halves is not touched by this.
    pub fn observed_named(
        old: Option<&EmbeddedStamp>,
        catalog: &EmbeddedSnapshot,
        file: &EmbeddedSnapshot,
        label_name: Option<&str>,
    ) -> EmbeddedStamp {
        let (catalog_now, file_now) = (catalog.prints(), file.prints());
        let named = label_name.map(|name| {
            let snapshot = EmbeddedSnapshot { label: name.to_string(), ..Default::default() }.canonical();
            at(&snapshot.prints(), LABEL)
        });
        let none: &[u64] = &[];
        let (old_catalog, old_file) = old.map_or((none, none), |o| (o.catalog.as_slice(), o.file.as_slice()));
        let mut base_catalog = Vec::with_capacity(catalog_now.len());
        let mut base_file = Vec::with_capacity(file_now.len());
        for (c, (now, seen)) in catalog_now.iter().zip(file_now.iter()).enumerate() {
            let (was_catalog, was_file) = (at(old_catalog, c), at(old_file, c));
            let alias = named.filter(|_| c == LABEL);
            let (bc, bf) = if catalog.same(file, c) {
                (*now, *seen)
            } else if was_catalog != 0 && was_file == 0 && (was_catalog == *seen || alias == Some(was_catalog)) {
                (was_catalog, *seen)
            } else if was_catalog == 0 && was_file == 0 && alias == Some(*now) {
                (*now, *seen)
            } else {
                (was_catalog, was_file)
            };
            base_catalog.push(bc);
            base_file.push(bf);
        }
        let seen = if base_file.as_slice() == file_now.as_slice() { Vec::new() } else { file_now.to_vec() };
        EmbeddedStamp { catalog: base_catalog, file: base_file, seen, problem: None, refused: old.map_or(0, |o| o.refused) }
    }

    /// What this record becomes when the photo is pointed at another file, which says `file` (`None`: it was not read, or
    /// could not be). The catalog's half stays, so that what waits to be written goes on waiting. A category's half of the
    /// file stays only where the new file says what the old one did, at the baseline or at the last read: anywhere else
    /// its value would pass for a change made since, and be newer than the catalog's. Then the new file is read as a check
    /// reads it ([`EmbeddedStamp::observed_named`]). A file that is missing or unreadable was the old one, and so was what
    /// a write was refused for: either goes with the first half that does, and where there was none.
    pub fn repointed(&self, catalog: &EmbeddedSnapshot, file: Option<&EmbeddedSnapshot>, label_name: Option<&str>) -> EmbeddedStamp {
        let now = file.map(EmbeddedSnapshot::prints);
        let mut kept = self.clone();
        let (mut had, mut dropped) = (false, false);
        for (c, was) in kept.file.iter_mut().enumerate() {
            if *was == 0 {
                continue;
            }
            had = true;
            let says = now.as_ref().map_or(0, |now| at(now, c));
            if says == 0 || (says != *was && says != at(&self.seen, c)) {
                (*was, dropped) = (0, true);
            }
        }
        if kept.file.iter().all(|print| *print == 0) {
            kept.file.clear();
            kept.seen.clear();
        }
        let problem = kept.problem.filter(|p| !matches!(p, EmbeddedProblem::Missing | EmbeddedProblem::Unreadable));
        let mut stamp = match file {
            Some(file) => EmbeddedStamp::observed_named(Some(&kept), catalog, file, label_name),
            None => kept,
        };
        let keeps = had && !dropped;
        (stamp.problem, stamp.refused) = if keeps { (problem, self.refused) } else { (None, 0) };
        if self.is_detached() {
            stamp.refused = DETACHED;
        }
        stamp
    }

    /// The record of a photo that was pointed at a file not recognised as its own: it has no baseline, and nothing of the
    /// photo is written into that file on its own, whatever is edited or checked afterwards, until the app has written the
    /// file or taken values from it because it was asked to ([`EmbeddedStamp::attach`]). It is kept as a mark in
    /// `refused`: a build that doesn't know the mark reads a record without a baseline.
    pub fn detached() -> EmbeddedStamp {
        EmbeddedStamp { refused: DETACHED, ..EmbeddedStamp::default() }
    }

    /// Whether the record is [`EmbeddedStamp::detached`].
    pub fn is_detached(&self) -> bool {
        self.refused == DETACHED
    }

    /// Ends [`EmbeddedStamp::detached`]: the app has written the file, or taken values from it.
    pub fn attach(&mut self) {
        if self.is_detached() {
            self.refused = 0;
        }
    }

    /// Sets what a write was refused for ([`EmbeddedStamp::refused`], 0: nothing). A detached record stays detached.
    pub fn set_refused(&mut self, fold: u64) {
        if !self.is_detached() {
            self.refused = fold;
        }
    }

    /// Whether the file saying `file` (a print per category) agrees with the record's half of the file, at the baseline or
    /// at the last read, in every category that has one.
    pub fn file_says(&self, file: &EmbeddedPrints) -> bool {
        self.file.iter().enumerate().all(|(c, was)| {
            let says = at(file, c);
            *was == 0 || (says != 0 && (says == *was || says == at(&self.seen, c)))
        })
    }

    /// `old` (or an empty stamp) with `problem` set; baselines untouched.
    pub fn failed(old: Option<&EmbeddedStamp>, problem: EmbeddedProblem) -> EmbeddedStamp {
        EmbeddedStamp { problem: Some(problem), ..old.cloned().unwrap_or_default() }
    }

    /// How category `c` stands, given the catalog's print of it now. No baseline, or a provisional one: unknown.
    pub fn category(&self, c: usize, catalog_now: u64) -> EmbeddedCategoryState {
        let (bc, bf) = (at(&self.catalog, c), at(&self.file, c));
        if bc == 0 || bf == 0 {
            return EmbeddedCategoryState::Unknown;
        }
        let seen = match at(&self.seen, c) {
            0 => bf,
            v => v,
        };
        match (catalog_now != bc, seen != bf) {
            (false, false) => EmbeddedCategoryState::Same,
            (true, false) => EmbeddedCategoryState::CatalogNewer,
            (false, true) => EmbeddedCategoryState::FileNewer,
            (true, true) => EmbeddedCategoryState::Conflict,
        }
    }

    /// How the photo stands over the categories in `mask`, given the catalog's prints now. A file that is missing,
    /// unreadable or can't be compared says so first; then a conflict (one category's, or both directions among
    /// them), then anything unknown, then the one direction, else in sync.
    pub fn state(&self, catalog_now: &EmbeddedPrints, mask: u16) -> EmbeddedState {
        match self.problem {
            Some(EmbeddedProblem::Missing) => EmbeddedState::Missing,
            Some(EmbeddedProblem::Unreadable) => EmbeddedState::Unreadable,
            Some(EmbeddedProblem::ExtendedXmp) => EmbeddedState::Unsupported,
            _ => self.compared(catalog_now, mask),
        }
    }

    /// How the baseline and the last read stand over the categories in `mask`, whatever problem the stamp carries
    /// (the order is that of [`EmbeddedStamp::state`], without the file's own states).
    fn compared(&self, catalog_now: &EmbeddedPrints, mask: u16) -> EmbeddedState {
        let (mut catalog, mut file, mut conflict, mut unknown) = (false, false, false, false);
        for (c, now) in catalog_now.iter().enumerate().filter(|(c, _)| enabled(mask, *c)) {
            match self.category(c, *now) {
                EmbeddedCategoryState::Same => {}
                EmbeddedCategoryState::CatalogNewer => catalog = true,
                EmbeddedCategoryState::FileNewer => file = true,
                EmbeddedCategoryState::Conflict => conflict = true,
                EmbeddedCategoryState::Unknown => unknown = true,
            }
        }
        if conflict || (catalog && file) {
            EmbeddedState::Conflict
        } else if unknown {
            EmbeddedState::Unknown
        } else if catalog {
            EmbeddedState::CatalogNewer
        } else if file {
            EmbeddedState::FileNewer
        } else {
            EmbeddedState::InSync
        }
    }

    /// An enabled category has a catalog baseline the catalog has moved away from.
    pub fn dirty(&self, catalog_now: &EmbeddedPrints, mask: u16) -> bool {
        catalog_now.iter().enumerate().any(|(c, now)| {
            let base = at(&self.catalog, c);
            enabled(mask, c) && base != 0 && base != *now
        })
    }

    /// `dirty`, not detached, not a conflict, and not refused for exactly this catalog state. A conflict the last read found
    /// stays one while the file can't be looked at (a problem on the stamp hides it from
    /// [`EmbeddedStamp::state`], not from here).
    pub fn pending(&self, catalog_now: &EmbeddedPrints, mask: u16) -> bool {
        !self.is_detached()
            && self.dirty(catalog_now, mask)
            && self.compared(catalog_now, mask) != EmbeddedState::Conflict
            && self.refused != embedded_fold(catalog_now, mask)
    }
}

impl Photo {
    /// Why this photo's file can't take part: "deleted", "virtualCopy", "browsed" (`local`), "notAFile", "format"
    /// (`format != "JPEG"`), "previewOnly" (a JPEG that stands in for an original kept elsewhere, as a linked
    /// photo's preview from its server: `preview_only` is set). `None`: a JPEG original of the catalog.
    pub fn embedded_unsupported(&self) -> Option<&'static str> {
        if self.deleted {
            Some("deleted")
        } else if self.copy_of.is_some() {
            Some("virtualCopy")
        } else if self.local {
            Some("browsed")
        } else if !matches!(self.source, Source::File { .. }) {
            Some("notAFile")
        } else if self.format != "JPEG" {
            Some("format")
        } else if self.preview_only.is_some() {
            Some("previewOnly")
        } else {
            None
        }
    }
}

impl Catalog {
    /// The catalog's side of `p`, with its label by the name the label set gives it.
    pub fn embedded_snapshot(&self, p: &Photo) -> EmbeddedSnapshot {
        let label = p.label.map(|l| self.label_name(l));
        EmbeddedSnapshot::of(p, label.as_deref())
    }

    /// From the stamp alone, no file read: Unsupported, Unknown without a stamp, else the stamp's state.
    pub fn embedded_state(&self, p: &Photo, mask: u16) -> EmbeddedState {
        if p.embedded_unsupported().is_some() {
            return EmbeddedState::Unsupported;
        }
        match &p.embedded {
            None => EmbeddedState::Unknown,
            Some(stamp) => stamp.state(&self.embedded_snapshot(p).prints(), mask),
        }
    }

    /// The photo's file can take part, it has a stamp, and the stamp is [`EmbeddedStamp::pending`] for the catalog
    /// as it is now.
    pub fn embedded_pending(&self, p: &Photo, mask: u16) -> bool {
        p.embedded_unsupported().is_none() && p.embedded.as_ref().is_some_and(|stamp| stamp.pending(&self.embedded_snapshot(p).prints(), mask))
    }
}

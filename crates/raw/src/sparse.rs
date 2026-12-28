//! Describing a raw file without reading its pixel data.
//!
//! [`probe_info`](crate::probe_info) and `lcc_meta::extract` read only a raw file's
//! headers, but those are a few hundred kilobytes of a file of tens of megabytes: an import from a
//! slow drive spends nearly all its time reading samples nothing looks at. [`header_plan`] says
//! which byte ranges of a file those readers need. It is asked about a buffer of the file's full
//! length in which only the ranges in `loaded` hold the file's bytes (the rest is zeros); the caller
//! loads the ranges it names and asks again. Once it says [`HeaderPlan::Ready`], probing the buffer
//! gives what probing the whole file gives.
//!
//! Only bulk sample data is left out: the strips and tiles of each large TIFF image (keeping the
//! start of the first one, where the coding headers a header probe validates sit), a CR3's image
//! tracks (keeping the raw track's coding headers and quantization maps, and the timed-metadata
//! track where Canon puts the as-shot white balance), a RAF's CFA strip (keeping its compression
//! header) and a Panasonic RW2's raw data. Formats whose header probe reads samples (NEF: masked
//! columns, for its header plan only; ORF: bit depth and CFA phase; PEF: dark borders; ARW6, for its header plan only: the
//! start of every tile) and anything else get [`HeaderPlan::Whole`] (which formats read samples is one table, `header_probe_of`), as
//! does a structure that is incomplete, inconsistent (a directory the reader cannot read, a child pointer it drops) or keeps
//! metadata inside its sample data: the plan never guesses. The directories it walks are the ones `lcc_tiff`'s reader reads, by
//! the reader's own primitives and child-pointer list ([`lcc_tiff::CHILD_IFD_TAGS`]); `tests/it/sparse_synthetic.rs` holds that
//! agreement, and every threshold, on synthetic files.
//!
//! Where the plan is the whole file for a reason an ordinary file might meet (a directory pointer within 13 bytes of the end of
//! the file, a CR3 raw track whose `CMP1` descriptor cannot be read, a child pointer of 0 whose table reaches a held-back
//! strip) it errs on the side of reading too much, which costs time and never a wrong answer; which of them real files hit is
//! not known from this repository (it has no corpus of raws): the layouts are pinned on synthetic files, and whether any
//! ordinary raw is read whole for one of those reasons is what `tests/it/sparse_corpus.rs` shows on the nightly corpus run.

use std::collections::HashSet;

use lcc_meta::cr3::{Cr3TrackKind, MAX_BOXES, XMP_UUID, is_cr3, parse_cr3};
use lcc_tiff::{ByteOrder, CHILD_IFD_TAGS, Tiff, TiffError, decode_value, directory_entries, entry_span, tags as t};

use crate::RawFormat;

/// Bytes kept at the start of a skipped block: the coding headers a header probe validates there
/// (lossless-JPEG frame headers, a RAF's compression header and stripe table) fit with room to spare.
const HEAD: u64 = 64 * 1024;
/// An image whose chunks hold fewer bytes than this is read (thumbnails, small previews).
const BULK: u64 = 256 * 1024;
/// The walk's bounds on TIFF structure are `lcc_tiff`'s reader's own defaults, taken from it: a walk that stopped later
/// than the reader (or a plan that said Ready where the reader fails) would let the two drift apart.
const MAX_IFDS: usize = lcc_tiff::DEFAULT_MAX_IFDS;
const MAX_ENTRIES: u64 = lcc_tiff::DEFAULT_MAX_ENTRIES as u64;
// (Top-level boxes a CR3 walk reads: `lcc_meta::cr3::MAX_BOXES`, the budget `parse_cr3` has for boxes in all, nested ones
// included, so this loop over top-level boxes alone can never reach its end before `parse_cr3` has: a file with more
// is described as the whole.)
/// Child IFDs listed by one `SubIFDs` entry: more is refused (the reader would follow them all).
const MAX_CHILDREN: u64 = 4096;
/// Entries read in all, and `SubIFDs` values looked at in all, however many directories the walk reaches: the per-IFD
/// caps above multiply (1024 directories x 8192 entries x 4096 values is 3.4e10 steps) and queued-offset dedup does
/// not bound reads of zero or repeated values. The entry total is `lcc_tiff`'s reader's. The `SubIFDs` values total
/// has no counterpart there (the reader visits each value as an IFD, which its IFD count bounds); it is the same
/// figure, a cost bound for this walk alone.
const MAX_TOTAL_ENTRIES: u64 = lcc_tiff::DEFAULT_MAX_ENTRIES_TOTAL as u64;
const MAX_TOTAL_CHILD_VALUES: u64 = MAX_TOTAL_ENTRIES;
/// Pending child-IFD offsets the walker may queue at once: no more than it can ever visit
/// (the same [`MAX_IFDS`] the seen set is held to, deduplicated as they are popped), so an alley
/// of hostile `SubIFDs` entries can't grow the queue into the tens of millions of pointers.
/// The plan never guesses: the walk refuses and the plan reports the whole file when it would go
/// past the cap.
const MAX_PENDING: usize = MAX_IFDS;
/// The RAF raw container's pointer to its raw IFD.
const RAF_RAW_IFD: u16 = 0xf000;

/// Byte ranges `[start, end)` of a file: sorted, disjoint and not touching.
///
/// Every query is a binary search or one linear merge: the lists are as long as a file's strips and
/// out-of-line values (a hostile TIFF can have millions of them), so a scan from the first span per
/// query is quadratic over a plan. [`Ranges::insert`] is for the odd range; many go through
/// [`Ranges::extend`] (one sort and merge), which is what a plan's loader does with the ranges it read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ranges(Vec<(u64, u64)>);

/// Append `span` to the sorted spans `out` (whose starts are not past `span`'s), merged with the last
/// one when they overlap or touch.
fn push_merged(out: &mut Vec<(u64, u64)>, span: (u64, u64)) {
    match out.last_mut() {
        Some(last) if span.0 <= last.1 => last.1 = last.1.max(span.1),
        _ => out.push(span),
    }
}

impl Ranges {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add `[start, end)` (nothing when it is empty). One binary search and one splice: the cost of
    /// moving the spans after it, so a loop of inserts over thousands of spans wants [`Ranges::extend`].
    pub fn insert(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        // spans before `lo` end before `start` (not even touching it), spans from `hi` on start after `end`:
        // the ones between overlap or touch the new range and become one with it
        let lo = self.0.partition_point(|&(_, b)| b < start);
        let hi = self.0.partition_point(|&(a, _)| a <= end).max(lo);
        let (mut start, mut end) = (start, end);
        if let Some(merged) = self.0.get(lo..hi)
            && let (Some(first), Some(last)) = (merged.first(), merged.last())
        {
            start = start.min(first.0);
            end = end.max(last.1);
        }
        self.0.splice(lo..hi, std::iter::once((start, end)));
    }

    /// Add every `[start, end)` of `spans` in one sort and merge (empty ones add nothing).
    pub fn extend(&mut self, spans: impl IntoIterator<Item = (u64, u64)>) {
        let mut add: Vec<(u64, u64)> = spans.into_iter().filter(|&(a, b)| a < b).collect();
        if add.is_empty() {
            return;
        }
        add.sort_unstable();
        let old = std::mem::take(&mut self.0);
        let mut out: Vec<(u64, u64)> = Vec::with_capacity(old.len().saturating_add(add.len()));
        let (mut old, mut add) = (old.into_iter().peekable(), add.into_iter().peekable());
        loop {
            let next = match (old.peek(), add.peek()) {
                (Some(o), Some(a)) if o <= a => old.next(),
                (Some(_), Some(_)) | (None, Some(_)) => add.next(),
                (Some(_), None) => old.next(),
                (None, None) => break,
            };
            if let Some(span) = next {
                push_merged(&mut out, span);
            }
        }
        self.0 = out;
    }

    /// Whether all of `[start, end)` is covered (an empty range always is).
    pub fn contains(&self, start: u64, end: u64) -> bool {
        // only the first span that ends after `start` can hold it: the spans are apart
        start >= end || self.0.get(self.0.partition_point(|&(_, b)| b <= start)).is_some_and(|&(a, b)| a <= start && end <= b)
    }

    /// Whether some of `[start, end)` is covered.
    pub fn overlaps(&self, start: u64, end: u64) -> bool {
        start < end && self.0.get(self.0.partition_point(|&(_, b)| b <= start)).is_some_and(|&(a, _)| a < end)
    }

    pub fn spans(&self) -> &[(u64, u64)] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Bytes covered.
    pub fn total(&self) -> u64 {
        self.0.iter().fold(0u64, |n, &(a, b)| n.saturating_add(b - a))
    }

    /// The parts of `[start, end)` not covered.
    pub fn gaps(&self, start: u64, end: u64) -> Ranges {
        let mut out = Vec::new();
        if start >= end {
            return Ranges(out);
        }
        // the gaps come in order, apart from each other: pushed, not merged in one by one
        let mut at = start;
        let first = self.0.partition_point(|&(_, b)| b <= start);
        for &(a, b) in self.0.get(first..).unwrap_or_default() {
            if a >= end {
                break;
            }
            if a > at {
                out.push((at, a));
            }
            at = at.max(b);
        }
        if at < end {
            out.push((at, end));
        }
        Ranges(out)
    }

    /// These ranges without the ones in `other`: one pass over both lists (after a binary search for where
    /// `other` first matters).
    pub fn minus(&self, other: &Ranges) -> Ranges {
        let mut out = Vec::new();
        let others = other.0.as_slice();
        // `j`: the first span of `other` that ends after the current span of `self` starts; it only moves forward,
        // the spans of `self` being in order
        let mut j = self.0.first().map_or(0, |&(a, _)| others.partition_point(|&(_, b)| b <= a));
        for &(a, b) in &self.0 {
            while others.get(j).is_some_and(|&(_, ob)| ob <= a) {
                j += 1;
            }
            let mut at = a;
            let mut k = j;
            while let Some(&(oa, ob)) = others.get(k) {
                if oa >= b {
                    break;
                }
                if oa > at {
                    out.push((at, oa));
                }
                at = at.max(ob);
                if ob > b {
                    break;
                }
                k += 1;
            }
            if at < b {
                out.push((at, b));
            }
            // (a span of `other` reaching past `b` may cut the next span of `self` too: `j` stays at it)
            j = k;
        }
        Ranges(out)
    }
}

/// What [`header_plan`] says about a partly loaded file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeaderPlan {
    /// Load these ranges (none of them loaded yet) and ask again.
    Need(Ranges),
    /// Everything the header readers look at is loaded: probing the buffer gives the whole file's
    /// result.
    Ready,
    /// The file can't be described from part of it (why): read it whole.
    Whole(&'static str),
}

/// What of the raw file in `bytes` a header probe reads. `bytes` has the file's full length;
/// only the ranges in `loaded` hold its bytes (see the module docs).
pub fn header_plan(bytes: &[u8], loaded: &Ranges) -> HeaderPlan {
    plan(bytes, loaded, false)
}

/// [`header_plan`] for a raw shown from its embedded preview (a coding not decoded yet): also what
/// [`crate::embedded_preview`] reads — a CR3's JPEG track and preview boxes, a RAF's JPEG, and for a TIFF raw every range a
/// preview may be taken from (`crate::preview::find_sources`, the one list the reader and this plan share: the directories'
/// JPEGs, the maker note's, Nikon's PreviewIFD, Olympus's CameraSettings preview, a plain CFA TIFF's RGB strips).
pub fn preview_plan(bytes: &[u8], loaded: &Ranges) -> HeaderPlan {
    plan(bytes, loaded, true)
}

/// What the walk of a TIFF-structured file's directories found, before any decision about its image data
/// ([`tiff_structure`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Structure {
    /// Not a TIFF container (CR3, RAF's header, another raw layout): there is no directory structure to walk.
    NotTiff,
    /// The walk refuses the structure (a cap passed, a directory or child pointer the reader cannot read): why.
    Refused(&'static str),
    /// Every directory table and out-of-line value the walk reaches lies in `loaded`, and so do the maker note's bytes and what
    /// the maker-note parser reads from them (the note's directory, the values of its entries): these ranges (the header, the
    /// tables, the values, the note's reads). What the readers of the file's tags and of a maker note's tags (Nikon's sensor
    /// window) look at is all there. (Not covered: directories a maker's own decoder opens beyond the note's first one, an
    /// Olympus sub-directory or Sony's SR2Private, unless they lie within the note's bytes, as a maker note's directories do in
    /// every layout this repository has a sample of; no corpus here shows a note whose later directories lie outside it.)
    Loaded(Ranges),
    /// The walk needs these ranges, none of them loaded, to go on.
    Need(Ranges),
}

/// The directory structure of the TIFF-structured file in `bytes` (the file's length; only the ranges in `loaded` hold its
/// bytes) as the plan walks it: [`Structure::Loaded`] when all of it lies in `loaded`, which says that no tag or value of the
/// file's directories, no maker note and no tag of its first directory lies past the loaded bytes (its sample data may). The
/// check behind a reader that opens part of a file and must know the part held every tag.
pub fn tiff_structure(bytes: &[u8], loaded: &Ranges) -> Structure {
    if Tiff::sniff(bytes).is_none() {
        return Structure::NotTiff;
    }
    let mut w = Want::new(bytes, loaded);
    match walk_tiff(&mut w, 0, bytes, &[]) {
        Err(why) => Structure::Refused(why),
        Ok(mut meta) => match w.into_plan() {
            Some(HeaderPlan::Need(need)) => Structure::Need(need),
            // (the walk asks for the tables and the values that locate directories and strips; the other values, a maker
            // note's among them, are part of the structure too, and so is what the note's parse reads: a note's offsets may
            // point past the note, as Nikon's sensor window would if its value lay there)
            _ => {
                if let Ok(tiff) = Tiff::parse(bytes) {
                    meta.extend(crate::preview::maker_note_reads(bytes, &tiff));
                }
                match meta.minus(loaded) {
                    missing if missing.is_empty() => Structure::Loaded(meta),
                    missing => Structure::Need(missing),
                }
            }
        },
    }
}

fn plan(bytes: &[u8], loaded: &Ranges, preview: bool) -> HeaderPlan {
    let mut w = Want::new(bytes, loaded);
    if !w.want(0, 16) {
        return w.into_plan().unwrap_or(HeaderPlan::Whole("file too short"));
    }
    if is_cr3(bytes) {
        cr3_plan(bytes, loaded, preview)
    } else if bytes.starts_with(b"FUJIFILMCCD-RAW") {
        // (its preview, the embedded JPEG, is read anyway: its metadata are there)
        raf_plan(bytes, loaded)
    } else if let Some(why) = plan_reads_whole(crate::probe(bytes), preview) {
        HeaderPlan::Whole(why)
    } else if Tiff::sniff(bytes).is_some() {
        tiff_plan(bytes, loaded, preview)
    } else {
        HeaderPlan::Whole("not a raw layout read in part")
    }
}

/// What a header probe ([`crate::probe_info`]) of a file of one format reads. The one table every site of the plan asks
/// (`match` without a wildcard: a format added to [`RawFormat`] has to be put in a row here, not planned by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderProbe {
    /// The container's structure and the coding headers at the start of the sample data: what the plan's ranges hold.
    Headers,
    /// Sample data too (NEF's masked columns, ORF's bit depth and CFA phase, PEF's dark borders, ERF's and MEF's blocks): the
    /// whole file.
    Samples,
    /// Planned by a function of its own (CR3, RAF) or not described in part (the rest): not by the TIFF plan.
    NotPlannedHere,
}

fn header_probe_of(format: RawFormat) -> HeaderProbe {
    match format {
        RawFormat::Nef | RawFormat::Nrw | RawFormat::Orf | RawFormat::Pef | RawFormat::Erf | RawFormat::Mef => HeaderProbe::Samples,
        RawFormat::Dng | RawFormat::Cr2 | RawFormat::Arw | RawFormat::Rw2 | RawFormat::Srw | RawFormat::CfaTiff | RawFormat::KodakDcs => {
            HeaderProbe::Headers
        }
        RawFormat::Cr3 | RawFormat::Raf | RawFormat::Crw | RawFormat::Mrw | RawFormat::X3f | RawFormat::Fits | RawFormat::OtherTiff => {
            HeaderProbe::NotPlannedHere
        }
    }
}

/// Why a plan of a file of `format` asks for the whole file before looking at its images, if it does. A header plan does
/// for every format whose header probe reads sample data. So does a preview plan, except for a NEF: what its probe reads
/// (the masked columns) is nothing an embedded preview shows.
fn plan_reads_whole(format: Option<RawFormat>, preview: bool) -> Option<&'static str> {
    if preview && format == Some(RawFormat::Nef) {
        return None;
    }
    header_probe_reads_samples(format, None)
}

/// Why a header probe of a file of `format` whose raw image is coded `compression` (when known) reads sample data, if it
/// does: then the plan is the whole file. Every site that decides it asks here: the format alone (before any image is
/// known) and per image (Sony's Compressed RAW 2, whose probe decodes the start of every tile, in any container; Samsung's
/// compressed strips, whose probe decodes the strip for the CFA phase and bit depth: 32770 also covers plain 12-bit packing,
/// which is read whole too rather than told apart here).
fn header_probe_reads_samples(format: Option<RawFormat>, compression: Option<u16>) -> Option<&'static str> {
    match (format, compression) {
        (Some(f), _) if header_probe_of(f) == HeaderProbe::Samples => Some("its header probe reads samples"),
        _ => header_probe_decodes_image(format, compression),
    }
}

/// Why a header probe of a file of `format` whose raw image is coded `compression` (when known) decodes far into its
/// image, if it does: a PEF (one without crop tags in its maker note decodes the whole image for its dark borders),
/// ERF and MEF (the white balance, and for ERF the white level, are measured over the whole strip), Sony's Compressed
/// RAW 2 (the start of every tile) and Samsung's compressed strips (the whole strip). A reader that keeps only the
/// start of each image (the engine's browse read) gives such a probe zeros, so it reads these whole; the other formats
/// whose probe reads samples (NEF, NRW, ORF) read only the start of the image, and are not named here. Pentax's own compression (65535) under a format of SRW is a Pentax-built Samsung body's PEF that a probe
/// of the file's head alone took for an SRW (its maker note past the head).
pub fn header_probe_decodes_image(format: Option<RawFormat>, compression: Option<u16>) -> Option<&'static str> {
    match (format, compression) {
        (Some(RawFormat::Pef), _) => Some("a PEF header probe may decode the image for its dark borders"),
        (Some(RawFormat::Erf | RawFormat::Mef), _) => Some("an ERF or MEF header probe measures the whole strip"),
        (_, Some(32766)) => Some("an ARW6 header probe reads its tiles"),
        (Some(RawFormat::Srw), Some(32770 | 32772 | 32773)) => Some("a compressed SRW header probe decodes its strip"),
        (Some(RawFormat::Srw), Some(65535)) => Some("a Samsung-made PEF header probe may decode the image for its dark borders"),
        _ => None,
    }
}

/// Collects the ranges a plan still needs.
struct Want<'a> {
    len: u64,
    loaded: &'a Ranges,
    /// What is missing, as found; merged once into the plan (merging each find into the ranges so
    /// far was a copy of them per find: quadratic over a file of many out-of-line values).
    need: Vec<(u64, u64)>,
    /// `need` is merged when it reaches this long, so repeated finds of one gap stay bounded by
    /// the distinct gaps (merging when it doubles keeps the cost linear).
    compact_at: usize,
}

impl<'a> Want<'a> {
    fn new(bytes: &[u8], loaded: &'a Ranges) -> Self {
        Self { len: bytes.len() as u64, loaded, need: Vec::new(), compact_at: 64 }
    }

    /// Whether `[start, end)` (clipped to the file) is loaded; asks for what isn't.
    fn want(&mut self, start: u64, end: u64) -> bool {
        let end = end.min(self.len);
        if self.loaded.contains(start, end) {
            return true;
        }
        self.need.extend(self.loaded.gaps(start, end).0);
        if self.need.len() >= self.compact_at {
            let mut merged = Ranges::new();
            merged.extend(std::mem::take(&mut self.need));
            self.need = merged.spans().to_vec();
            self.compact_at = (self.need.len() * 2).max(64);
        }
        false
    }

    /// `Need` when something is missing.
    fn into_plan(self) -> Option<HeaderPlan> {
        let mut need = Ranges::new();
        need.extend(self.need);
        (!need.is_empty()).then_some(HeaderPlan::Need(need))
    }
}

/// Everything but `holes` is needed. `meta` (IFD tables and out-of-line values) must not lie in a
/// hole; once all is loaded, `ready` decides.
fn finish(len: u64, loaded: &Ranges, holes: &Ranges, meta: &Ranges, ready: impl FnOnce() -> HeaderPlan) -> HeaderPlan {
    if holes.spans().iter().any(|&(a, b)| meta.overlaps(a, b)) {
        return HeaderPlan::Whole("metadata inside sample data");
    }
    let missing = holes.gaps(0, len).minus(loaded);
    if missing.is_empty() { ready() } else { HeaderPlan::Need(missing) }
}

fn tiff_plan(bytes: &[u8], loaded: &Ranges, preview: bool) -> HeaderPlan {
    let len = bytes.len() as u64;
    let mut w = Want::new(bytes, loaded);
    let meta = match walk_tiff(&mut w, 0, bytes, &[]) {
        Ok(meta) => meta,
        Err(why) => return HeaderPlan::Whole(why),
    };
    if let Some(plan) = w.into_plan() {
        return plan;
    }
    // (the Make is usually in the first kilobytes: a NEF, PEF or ORF is known before the rest is read)
    let format = crate::probe(bytes);
    if let Some(why) = plan_reads_whole(format, preview) {
        return HeaderPlan::Whole(why);
    }
    let Ok(tiff) = Tiff::parse(bytes) else { return HeaderPlan::Whole("TIFF structure") };
    // An SRF counts as ARW, whose row in the table is `Headers`, but its probe measures black and white balance from
    // the samples; the model, not the format, tells them apart.
    if format == Some(RawFormat::Arw) && tiff.ifds.first().is_some_and(|i| crate::vendor::srf::applies(&i.string(t::MODEL).unwrap_or_default())) {
        return HeaderPlan::Whole("an SRF header probe reads its samples");
    }
    let mut holes = Ranges::new();
    let mut spans = Vec::new();
    for ifd in tiff.all_ifds() {
        let chunks: Vec<(u64, u64)> = match ifd.image() {
            // a preview's strips are read when the preview is wanted: only the raw image is skipped
            Ok(info) if preview && !matches!(info.photometric, t::photometric::CFA | t::photometric::LINEAR_RAW) => continue,
            // a Hasselblad's uncompressed RGB strips are its only preview, which a header probe's caller shows as well
            // (`embedded_preview` reads them for a plain CFA TIFF): never a hole, or the preview reads as zeros
            Ok(info) if format == Some(RawFormat::CfaTiff) && info.photometric == t::photometric::RGB && info.compression == t::compression::NONE => {
                continue;
            }
            Ok(info) => {
                // (a header probe that decodes sample data of this image; a preview reads none)
                if !preview && let Some(why) = header_probe_reads_samples(format, Some(info.compression)) {
                    return HeaderPlan::Whole(why);
                }
                info.chunks(len).iter().map(|c| (c.offset, c.len)).collect()
            }
            // a raw IFD without the tags a TIFF image needs (an older CR2's) still lists its strips
            Err(_) => match (ifd.u64s(t::STRIP_OFFSETS), ifd.u64s(t::STRIP_BYTE_COUNTS)) {
                (Some(offsets), Some(counts)) if offsets.len() == counts.len() => offsets.into_iter().zip(counts).collect(),
                _ => continue,
            },
        };
        let total = chunks.iter().fold(0u64, |n, c| n.saturating_add(c.1));
        if total < BULK {
            continue;
        }
        spans.extend(chunks.iter().enumerate().map(|(i, &(offset, size))| {
            let start = if i == 0 { offset.saturating_add(HEAD) } else { offset };
            (start, offset.saturating_add(size).min(len))
        }));
    }
    holes.extend(spans);
    // A Panasonic RW2 keeps its raw data from `RawDataOffset` to the end, outside any TIFF image.
    if holes.is_empty()
        && bytes.starts_with(b"IIU\0")
        && let Some(off) = tiff.ifds.first().and_then(|i| i.u64(crate::vendor::rw2::RAW_OFFSET))
    {
        holes.insert(off.saturating_add(HEAD), len);
    }
    // A preview plan reads what `embedded_preview` may take: a hole may not cut a source it would pick from, however raw the
    // image it is stored as (a lossy DNG's picture is a DCT JPEG in a LinearRaw image).
    let mut unread = Ranges::new();
    if preview {
        match previews_cut_by(&tiff, bytes, loaded, &holes, format) {
            Ok(cut) => {
                holes = holes.minus(&cut.keep);
                unread = cut.unread;
            }
            Err(why) => return HeaderPlan::Whole(why),
        }
    }
    // (the format was probed above, from these bytes: a probe that reads samples has returned already)
    let plan = finish(len, loaded, &holes, &meta, || match format.map(header_probe_of) {
        Some(HeaderProbe::Headers) => HeaderPlan::Ready,
        Some(HeaderProbe::Samples) if preview && format == Some(RawFormat::Nef) => HeaderPlan::Ready,
        Some(HeaderProbe::Samples) => HeaderPlan::Whole("its header probe reads samples"),
        Some(HeaderProbe::NotPlannedHere) | None => HeaderPlan::Whole("not a supported raw"),
    });
    // What the preview sources were judged from and is not loaded: a plan that judged them over zeros is not Ready. (Whatever
    // lies outside the holes is asked for above anyway; this is what makes that a rule of the plan, not a coincidence.)
    match plan {
        HeaderPlan::Ready if !unread.is_empty() => HeaderPlan::Need(unread),
        HeaderPlan::Need(mut need) if !unread.is_empty() => {
            need.extend(unread.spans().iter().copied());
            HeaderPlan::Need(need)
        }
        other => other,
    }
}

/// What [`previews_cut_by`] decided.
#[derive(Debug, Default, PartialEq, Eq)]
struct Cut {
    /// Sources a hole cuts that a preview may be taken from: to be loaded whole, out of the holes.
    keep: Ranges,
    /// What the decision was made over and is not loaded: the plan is not Ready until it is.
    unread: Ranges,
}

/// The sources a preview may be taken from ([`crate::preview::find_sources`], the list `embedded_preview` chooses from) that
/// `holes` cut, and so must be loaded whole instead. A source whose first bytes are in a hole is loaded whole too (they cannot
/// be looked at); one whose first bytes are loaded is judged from them as the preview reader judges it
/// ([`crate::preview::Source::verdict`]): a displayable picture is kept, another coding (a lossless raw's) or not a JPEG is
/// held back; a start that looks like a JPEG's but has no frame header within [`HEAD`] bytes cannot be judged, and the file is
/// read whole. The plan fails closed where it cannot see: a head that is not loaded yet is not judged (it is [`Cut::unread`]:
/// asked for, and judged again with it), the bytes the sources were found from (a maker note's, the directories in it) that
/// are not loaded are `unread` too, and ones in a hole make the file read whole, as sources found over zeros are not the
/// file's.
fn previews_cut_by(tiff: &Tiff, bytes: &[u8], loaded: &Ranges, holes: &Ranges, format: Option<RawFormat>) -> Result<Cut, &'static str> {
    use crate::preview::{Verdict, find_sources};
    let len = bytes.len() as u64;
    let found = find_sources(bytes, tiff, format);
    let mut cut = Cut::default();
    let mut unread: Vec<(u64, u64)> = Vec::new();
    let consult = |start: u64, end: u64, unread: &mut Vec<(u64, u64)>| {
        let end = end.min(len);
        unread.extend(loaded.gaps(start, end).spans().iter().copied());
    };
    // Reads run in reader order: the maker note's bytes, then what its parse reached from them. A later read's extent may be
    // judged from skipped bytes (a directory count, or entries its table runs into — a Pixel 4a DNG's note read over 0xFF hit
    // the raw strips, over 0 it did not), so past the first read we ask for a fixed window at the first missing byte and
    // re-judge next round: the plan is the same whatever the skipped bytes hold.
    const READ_WINDOW: u64 = 4 * 1024;
    for (i, &(start, end)) in found.reads.iter().enumerate() {
        let end = end.min(len);
        let gaps = loaded.gaps(start, end);
        let Some(&(first, _)) = gaps.spans().first() else {
            if holes.overlaps(start, end) {
                return Err("a preview source found in sample data");
            }
            continue;
        };
        if i == 0 {
            if holes.overlaps(start, end) {
                return Err("a preview source found in sample data");
            }
            cut.unread = gaps;
            return Ok(cut);
        }
        let window = loaded.gaps(first, first.saturating_add(READ_WINDOW).min(len)).minus(holes);
        if window.is_empty() {
            return Err("a preview source found in sample data");
        }
        cut.unread = window;
        return Ok(cut);
    }
    for source in &found.sources {
        let (start, end) = (source.start, source.end);
        if !holes.overlaps(start, end) {
            continue;
        }
        let head_end = start.saturating_add(HEAD).min(end);
        if holes.overlaps(start, head_end) {
            cut.keep.insert(start, end);
            continue;
        }
        if !loaded.contains(start, head_end) {
            consult(start, head_end, &mut unread);
            continue;
        }
        let head = usize::try_from(start).ok().zip(usize::try_from(head_end).ok()).and_then(|(a, b)| bytes.get(a..b));
        match head.map(|h| source.verdict(h)) {
            Some(Verdict::Taken) => cut.keep.insert(start, end),
            Some(Verdict::Skipped) => {}
            Some(Verdict::Undetermined) => return Err("a preview JPEG whose frame header is not in its kept head"),
            None => return Err("a preview source outside the file"),
        }
    }
    cut.unread.extend(unread);
    Ok(cut)
}

/// Walk the IFDs of the TIFF in `data` (which starts at `origin` in the file) as `lcc_tiff`'s
/// reader does — the chain, `SubIFDs`, Exif, GPS and Interop ([`CHILD_IFD_TAGS`]), plus the `extra` pointer tags — through
/// the reader's own [`directory_entries`] and [`entry_span`], so a directory and an entry it drops are dropped here too.
/// Asks for every IFD table and for the values that locate IFDs and image chunks. Returns the IFD tables and out-of-line
/// values found (absolute ranges); incomplete while `w` needs more.
///
/// A child pointer of 0 is followed: the reader parses a directory at offset 0 for it (the file header read as an entry count and
/// a table of entries, up to 98 KiB), so the walk covers that table and the values of its entries like any other directory. (A
/// first-directory offset or a next pointer of 0 ends the chain, for the reader and here.) Whether real files carry zero child
/// pointers is not known: if one does, its plan covers a table the reader reads and finds nothing useful in; the nightly corpus
/// run is where that would show as a whole-file read.
///
/// A directory the reader cannot read because it ends inside its entry table, and a pointer to a child directory that the
/// reader drops as unreadable, are refused (the plan is the whole file): over-reading is safe, a walk that carries on past
/// what the reader stopped at is not a description of what the reader reads.
fn walk_tiff(w: &mut Want, origin: u64, data: &[u8], extra: &[u16]) -> Result<Ranges, &'static str> {
    let len = data.len() as u64;
    let at = |rel: u64| origin.saturating_add(rel);
    let mut meta = Ranges::new();
    if !w.want(origin, at(len.min(16))) {
        return Ok(meta);
    }
    let (order, big) = Tiff::sniff(data).ok_or("not a TIFF")?;
    let first = if big { order.read_u64(data, 8) } else { order.read_u32(data, 4).map(u64::from) }.ok_or("truncated TIFF header")?;
    meta.insert(origin, at(len.min(if big { 16 } else { 8 })));
    let (head, entry, inline) = if big { (8u64, 20u64, 8u64) } else { (2, 12, 4) };
    let offset_at = |pos: u64| -> Option<u64> {
        let pos = usize::try_from(pos).ok()?;
        if big { order.read_u64(data, pos) } else { order.read_u32(data, pos).map(u64::from) }
    };
    // (a first-directory offset of 0 is no directory to the reader: the chain starts at a non-zero offset and ends at 0. A
    // child pointer of 0 is one, below)
    let mut stack = if first == 0 { Vec::new() } else { vec![first] };
    let mut seen = HashSet::new();
    // Every offset ever queued: the pending cap counts distinct IFDs, so a thousand references to
    // one child cost one visit, not a thousand.
    let mut queued = HashSet::from([first]);
    // Every IFD table and out-of-line value, collected and merged once at the end: an insert
    // per entry would scan the ranges of every entry before it — quadratic in the metadata
    // this walker collects.
    let mut spans: Vec<(u64, u64)> = Vec::new();
    let (mut entries_read, mut child_values) = (0u64, 0u64);
    while let Some(off) = stack.pop() {
        if off >= len || seen.contains(&off) {
            continue;
        }
        // the reader stops at its "IFD count" cap, in its own visiting order (children before the chain's next
        // directory) and not this walk's: past the cap this walk cannot know which directories it read, so the plan
        // is the whole file rather than a Ready that names a different set
        if seen.len() >= MAX_IFDS {
            return Err("too many IFDs to walk");
        }
        seen.insert(off);
        if !w.want(at(off), at(off.saturating_add(head))) {
            continue;
        }
        let dir = match directory_entries(data, off, order, big, MAX_ENTRIES as usize) {
            Ok(dir) => dir,
            // an empty directory: the reader skips it (and reads nothing from it) as well
            Err(TiffError::Invalid(_)) => continue,
            // a count the file ends before, or no room for one entry: the reader fails the directory, and this walk
            // does not decide what the file's structure is past that
            Err(_) => return Err("a directory that ends inside its entry table"),
        };
        let read = dir.read() as u64;
        entries_read = entries_read.saturating_add(read);
        if entries_read > MAX_TOTAL_ENTRIES {
            return Err("too many IFD entries to walk");
        }
        let table = off.saturating_add(head);
        let table_end = table.saturating_add(read.saturating_mul(entry));
        // the reader reads the next-IFD pointer only when every entry fits
        let complete = read == dir.declared();
        let end = if complete { table_end.saturating_add(inline).min(len) } else { table_end };
        if !w.want(at(off), at(end)) {
            continue;
        }
        spans.push((at(off), at(end)));
        for p in dir.positions() {
            let Some(tag) = order.read_u16(data, p) else { continue };
            let child = CHILD_IFD_TAGS.contains(&tag) || extra.contains(&tag);
            let Some(span) = entry_span(data, p, order, big, 0) else {
                // the reader drops this entry (an unknown type, a count that overflows, values past the file): a pointer
                // to a directory is then a directory it never reads, which the plan does not take as read
                if child {
                    return Err("a child IFD pointer the reader cannot read");
                }
                continue;
            };
            let value_end = span.start.saturating_add(span.len);
            if span.len > inline {
                spans.push((at(span.start), at(value_end)));
            }
            let locates = child || matches!(tag, t::STRIP_OFFSETS | t::STRIP_BYTE_COUNTS | t::TILE_OFFSETS | t::TILE_BYTE_COUNTS);
            if !locates || !w.want(at(span.start), at(value_end)) || !child {
                continue;
            }
            // the reader follows every `SubIFDs` value and the first value of the other pointers: a list this walk
            // would cut short is a list it did not see, so it is refused, never truncated
            if tag == t::SUB_IFDS && span.count > MAX_CHILDREN {
                return Err("too many SubIFDs values in one entry to walk");
            }
            let take = if tag == t::SUB_IFDS { span.count } else { span.count.min(1) };
            child_values = child_values.saturating_add(take);
            if child_values > MAX_TOTAL_CHILD_VALUES {
                return Err("too many SubIFDs values to walk");
            }
            // the values as the reader takes them: whole numbers only (a negative one, or a value of a type that is not
            // an integer, is not a pointer to it), `SubIFDs` up to the first that is not
            let bytes = usize::try_from(span.start)
                .ok()
                .zip(usize::try_from(take.saturating_mul(span.field_type.size() as u64)).ok())
                .and_then(|(a, n)| data.get(a..a.checked_add(n)?));
            let Some(bytes) = bytes else { return Err("a child IFD pointer the reader cannot read") };
            let value = decode_value(order, span.field_type, bytes);
            let pointers = if tag == t::SUB_IFDS { value.to_u64_vec() } else { value.get_u64(0).into_iter().collect() };
            for v in pointers {
                // (a pointer of 0 is followed: the reader parses a directory at the start of the file for it, its count the
                // header's first two bytes, as it does for any other value. Only the chain's next pointer ends at 0.)
                if v >= len || !queued.insert(v) {
                    continue;
                }
                if stack.len() >= MAX_PENDING {
                    return Err("too many child IFDs queued to visit");
                }
                stack.push(v);
            }
        }
        if complete && let Some(next) = offset_at(table_end).filter(|&next| next != 0 && next < len && queued.insert(next)) {
            if stack.len() >= MAX_PENDING {
                return Err("too many child IFDs queued to visit");
            }
            stack.push(next);
        }
    }
    meta.extend(spans);
    Ok(meta)
}

fn be32(bytes: &[u8], at: u64) -> Option<u64> {
    ByteOrder::Big.read_u32(bytes, usize::try_from(at).ok()?).map(u64::from)
}

fn be64(bytes: &[u8], at: u64) -> Option<u64> {
    ByteOrder::Big.read_u64(bytes, usize::try_from(at).ok()?)
}

/// A CR3 is read where `lcc_meta::cr3::parse_cr3` and the CR3 decoder look: the file type,
/// `moov` and the XMP `uuid` box, the first sample of each timed-metadata (`CTMD`) track, and the
/// main raw track's coding headers and quantization maps. Previews and image tracks are skipped,
/// unless `preview`: then every top-level box but `mdat` and the JPEG tracks are read too.
fn cr3_plan(bytes: &[u8], loaded: &Ranges, preview: bool) -> HeaderPlan {
    let len = bytes.len() as u64;
    let mut w = Want::new(bytes, loaded);
    // top-level boxes, walked as `parse_cr3` walks them (it stops at the first malformed header)
    let mut at = 0u64;
    let mut boxes = 0;
    while at.saturating_add(8) <= len {
        // the loop ran out of boxes, not of file: another box follows the ones read, and the plan never guesses (a
        // loop that ended on a header it could not read, or one not loaded yet, has not reached the cap)
        if boxes >= MAX_BOXES {
            return HeaderPlan::Whole("too many CR3 boxes");
        }
        boxes += 1;
        // size, type, a 64-bit size and a uuid
        if !w.want(at, at.saturating_add(32)) {
            break;
        }
        let Some(size) = be32(bytes, at) else { break };
        let (box_len, hdr) = match size {
            0 => (len - at, 8),
            1 => match be64(bytes, at + 8) {
                Some(l) => (l, 16),
                None => break,
            },
            n => (n, 8),
        };
        let Some(end) = at.checked_add(box_len).filter(|&e| e <= len && box_len >= hdr) else { break };
        let kind = bytes.get(at as usize + 4..at as usize + 8);
        let needed = match kind {
            Some(b"mdat") => false,
            Some(b"moov") => true,
            Some(b"uuid") => preview || bytes.get((at + hdr) as usize..(at + hdr + 16) as usize) == Some(XMP_UUID.as_slice()),
            _ => preview,
        };
        if needed {
            w.want(at, end);
        }
        at = end;
    }
    if let Some(plan) = w.into_plan() {
        return plan;
    }
    let mut w = Want::new(bytes, loaded);
    let Some(cr3) = parse_cr3(bytes) else { return HeaderPlan::Whole("CR3 structure") };
    for track in &cr3.tracks {
        if (track.kind == Cr3TrackKind::Other(*b"CTMD") || preview && track.kind == Cr3TrackKind::Jpeg)
            && let Some((offset, size)) = track.data
        {
            w.want(offset as u64, offset.saturating_add(size) as u64);
        }
    }
    if let Some(track) = crate::vendor::cr3::main_track(&cr3.tracks)
        && let Some((offset, size)) = track.data
    {
        // a raw track whose coding descriptor cannot be read names no coding-header ranges: the plan does not go on as if
        // its coding had none (the header probe's own reading of it is not one this plan has seen)
        let Some(coding) = track.compression(bytes) else { return HeaderPlan::Whole("CR3 coding descriptor") };
        let o = offset as u64;
        if w.want(o, o.saturating_add(u64::from(coding.header_size)))
            && let Some(sample) = bytes.get(offset..offset.saturating_add(size))
        {
            // coding headers that cannot be read name no ranges: the plan does not go on as if there were none
            let Ok(ranges) = crate::vendor::crx::header_ranges(sample, &coding) else { return HeaderPlan::Whole("CRX coding headers") };
            for r in ranges {
                w.want(o.saturating_add(r.start as u64), o.saturating_add(r.end as u64));
            }
        }
    }
    w.into_plan().unwrap_or(HeaderPlan::Ready)
}

/// A RAF is read whole but for its CFA strip: the header, the embedded JPEG (its metadata), the
/// record directory and the raw container's IFDs and compression header.
fn raf_plan(bytes: &[u8], loaded: &Ranges) -> HeaderPlan {
    let len = bytes.len() as u64;
    let mut w = Want::new(bytes, loaded);
    if !w.want(0, 160) {
        return w.into_plan().unwrap_or(HeaderPlan::Whole("RAF header"));
    }
    let (Some(start), Some(size)) = (be32(bytes, 100), be32(bytes, 104)) else { return HeaderPlan::Whole("RAF header") };
    let Some(end) = start.checked_add(size).filter(|&e| start > 0 && size > 0 && e <= len) else { return HeaderPlan::Whole("RAF raw container") };
    let Some(container) = bytes.get(start as usize..end as usize) else { return HeaderPlan::Whole("RAF raw container") };
    let meta = match walk_tiff(&mut w, start, container, &[RAF_RAW_IFD]) {
        Ok(meta) => meta,
        Err(why) => return HeaderPlan::Whole(why),
    };
    if let Some(plan) = w.into_plan() {
        return plan;
    }
    let Ok(ifd) = crate::vendor::raf::raw_ifd(container) else { return HeaderPlan::Whole("RAF raw IFD") };
    let (Some(off), Some(strip)) = (ifd.u64(0xf007), ifd.u64(0xf008)) else { return HeaderPlan::Whole("RAF raw strip") };
    let mut holes = Ranges::new();
    if strip >= BULK {
        let s = start.saturating_add(off);
        holes.insert(s.saturating_add(HEAD), s.saturating_add(strip).min(end));
    }
    // the embedded JPEG (what `embedded_preview` takes, and the file's metadata) is not held back, wherever the header puts it
    if let Some(jpeg) = crate::vendor::raf::jpeg_range(bytes) {
        let mut keep = Ranges::new();
        keep.insert(jpeg.start as u64, jpeg.end as u64);
        holes = holes.minus(&keep);
    }
    finish(len, loaded, &holes, &meta, || HeaderPlan::Ready)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run a plan to its end, loading from `file` what it asks for; the buffer's unloaded bytes are `fill`.
    pub(crate) fn run(file: &[u8], prefix: usize, fill: u8) -> (HeaderPlan, Vec<u8>, Ranges) {
        let mut buf = vec![fill; file.len()];
        let mut loaded = Ranges::new();
        let load = |buf: &mut Vec<u8>, loaded: &mut Ranges, a: u64, b: u64| {
            buf[a as usize..b as usize].copy_from_slice(&file[a as usize..b as usize]);
            loaded.insert(a, b);
        };
        load(&mut buf, &mut loaded, 0, prefix.min(file.len()) as u64);
        for _ in 0..32 {
            match header_plan(&buf, &loaded) {
                HeaderPlan::Need(r) => {
                    for &(a, b) in r.spans() {
                        assert!(!loaded.overlaps(a, b), "asked again for {a}..{b}");
                        // (no range of a plan lies past the file: a reader that loads what it names, as the placement reader
                        // does, is never asked for bytes that do not exist)
                        assert!(a < b && b <= file.len() as u64, "asked for {a}..{b} of a file of {} bytes", file.len());
                        load(&mut buf, &mut loaded, a, b);
                    }
                }
                done => return (done, buf, loaded),
            }
        }
        panic!("no answer after 32 rounds");
    }

    #[test]
    fn ranges_merge_and_subtract() {
        let mut r = Ranges::new();
        r.insert(10, 20);
        r.insert(30, 40);
        r.insert(20, 25); // touching: merged
        r.insert(5, 5); // empty
        assert_eq!(r.spans(), &[(10, 25), (30, 40)]);
        r.insert(0, 100);
        assert_eq!(r.spans(), &[(0, 100)]);
        let mut r = Ranges::new();
        r.insert(10, 20);
        r.insert(30, 40);
        assert!(r.contains(12, 18) && r.contains(5, 5) && !r.contains(15, 35));
        assert!(r.overlaps(15, 35) && !r.overlaps(20, 30));
        assert_eq!(r.gaps(0, 50).spans(), &[(0, 10), (20, 30), (40, 50)]);
        assert_eq!(r.gaps(12, 18).spans(), &[] as &[(u64, u64)]);
        let mut cut = Ranges::new();
        cut.insert(15, 32);
        assert_eq!(r.minus(&cut).spans(), &[(10, 15), (32, 40)]);
        assert_eq!(r.total(), 20);
    }

    /// The reference the span list is held to: one flag per byte of a small file, everything computed by looking at
    /// every byte. (Touching ranges are one range here by construction, as they are in [`Ranges`].)
    #[derive(Clone)]
    struct Model(Vec<bool>);

    const UNIVERSE: u64 = 48;

    impl Model {
        fn new() -> Self {
            Model(vec![false; UNIVERSE as usize])
        }

        fn insert(&mut self, a: u64, b: u64) {
            for i in a..b.min(UNIVERSE) {
                self.0[i as usize] = true;
            }
        }

        fn covered(&self, i: u64) -> bool {
            self.0.get(i as usize).copied().unwrap_or(false)
        }

        /// The runs of bytes in `[a, b)` that are `covered` (or not), as `[start, end)`.
        fn runs(&self, a: u64, b: u64, covered: bool) -> Vec<(u64, u64)> {
            let mut out: Vec<(u64, u64)> = Vec::new();
            for i in a..b {
                if self.covered(i) == covered {
                    match out.last_mut() {
                        Some(last) if last.1 == i => last.1 = i + 1,
                        _ => out.push((i, i + 1)),
                    }
                }
            }
            out
        }

        fn spans(&self) -> Vec<(u64, u64)> {
            self.runs(0, UNIVERSE, true)
        }

        fn contains(&self, a: u64, b: u64) -> bool {
            a >= b || (a..b).all(|i| self.covered(i))
        }

        fn overlaps(&self, a: u64, b: u64) -> bool {
            (a..b).any(|i| self.covered(i))
        }

        fn gaps(&self, a: u64, b: u64) -> Vec<(u64, u64)> {
            self.runs(a, b, false)
        }

        fn minus(&self, other: &Model) -> Model {
            Model((0..UNIVERSE).map(|i| self.covered(i) && !other.covered(i)).collect())
        }
    }

    /// A deterministic stream (xorshift64*): the same cases on every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        /// A number in `0..=max`.
        fn upto(&mut self, max: u64) -> u64 {
            (self.next() >> 11) % (max + 1)
        }

        /// A range of the small file: empty, inverted (end before start), a point away from everything or a stretch.
        fn range(&mut self) -> (u64, u64) {
            let a = self.upto(UNIVERSE);
            match self.upto(5) {
                0 => (a, a),
                1 => (a, self.upto(UNIVERSE)),
                2 => (a, (a + 1).min(UNIVERSE)),
                _ => (a, (a + self.upto(9)).min(UNIVERSE)),
            }
        }
    }

    /// The invariant every list keeps: sorted, each span non-empty, and apart from the next (not even touching).
    fn assert_invariant(r: &Ranges, context: &str) {
        for w in r.spans().windows(2) {
            assert!(w[0].1 < w[1].0, "{context}: {:?} touches or overlaps {:?} in {:?}", w[0], w[1], r.spans());
        }
        assert!(r.spans().iter().all(|&(a, b)| a < b), "{context}: an empty span in {:?}", r.spans());
    }

    /// A random set, in the model and as ranges, built by single inserts in any order and by bulk extends.
    fn random_set(rng: &mut Rng) -> (Ranges, Model) {
        let (mut r, mut m) = (Ranges::new(), Model::new());
        for _ in 0..rng.upto(10) {
            if rng.upto(3) == 0 {
                let batch: Vec<(u64, u64)> = (0..rng.upto(6)).map(|_| rng.range()).collect();
                for &(a, b) in &batch {
                    m.insert(a, b);
                }
                r.extend(batch);
            } else {
                let (a, b) = rng.range();
                m.insert(a, b);
                r.insert(a, b);
            }
            assert_invariant(&r, "building");
        }
        (r, m)
    }

    /// Every operation of [`Ranges`] equals the byte-by-byte model over hundreds of random sets: touching, overlapping,
    /// nested, empty, inverted, adjacent and out-of-order ranges, singly and in bulk.
    #[test]
    fn ranges_equal_the_byte_model() {
        for seed in 1..=600u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let (r, m) = random_set(&mut rng);
            let (o, om) = random_set(&mut rng);
            let ctx = format!("seed {seed}: {:?} / {:?}", r.spans(), o.spans());
            assert_eq!(r.spans(), m.spans().as_slice(), "{ctx}");
            assert_eq!(r.is_empty(), m.spans().is_empty(), "{ctx}");
            assert_eq!(r.total(), m.0.iter().filter(|&&c| c).count() as u64, "{ctx}");
            for _ in 0..40 {
                let (a, b) = rng.range();
                assert_eq!(r.contains(a, b), m.contains(a, b), "{ctx}: contains({a}, {b})");
                assert_eq!(r.overlaps(a, b), m.overlaps(a, b), "{ctx}: overlaps({a}, {b})");
                let gaps = r.gaps(a, b);
                assert_invariant(&gaps, &ctx);
                assert_eq!(gaps.spans(), m.gaps(a, b).as_slice(), "{ctx}: gaps({a}, {b})");
            }
            let diff = r.minus(&o);
            assert_invariant(&diff, &ctx);
            assert_eq!(diff.spans(), m.minus(&om).spans().as_slice(), "{ctx}: minus");
            // a range added to the set as it is: singly, and in a bulk with the same range
            let (a, b) = rng.range();
            let (mut one, mut bulk, mut mm) = (r.clone(), r.clone(), m.clone());
            one.insert(a, b);
            bulk.extend([(a, b)]);
            mm.insert(a, b);
            assert_eq!(one.spans(), mm.spans().as_slice(), "{ctx}: insert({a}, {b})");
            assert_eq!(bulk, one, "{ctx}: extend([({a}, {b})]) is insert");
            // two sets joined: extend with another set's spans (already sorted) equals inserting each of them
            let mut joined = r.clone();
            joined.extend(o.spans().iter().copied());
            let mut each = r.clone();
            for &(a, b) in o.spans() {
                each.insert(a, b);
            }
            assert_eq!(joined, each, "{ctx}: extend of a set is inserts of its spans");
            assert_invariant(&joined, &ctx);
        }
    }

    /// The edge cases of the order of insertion, named: a range touching a span on the right, on the left, bridging two
    /// (touching both), swallowing three, nested in one, equal to one, and added before the first or after the last.
    #[test]
    fn insert_merges_every_touching_and_overlapping_neighbour() {
        let base = || {
            let mut r = Ranges::new();
            r.extend([(10, 20), (30, 40), (50, 60)]);
            r
        };
        for (add, want) in [
            ((20, 25), vec![(10, 25), (30, 40), (50, 60)]),           // touches the end of one
            ((5, 10), vec![(5, 20), (30, 40), (50, 60)]),             // touches the start of one
            ((20, 30), vec![(10, 40), (50, 60)]),                     // bridges two, touching both
            ((0, 100), vec![(0, 100)]),                               // swallows all
            ((12, 18), vec![(10, 20), (30, 40), (50, 60)]),           // nested
            ((10, 20), vec![(10, 20), (30, 40), (50, 60)]),           // equal
            ((0, 5), vec![(0, 5), (10, 20), (30, 40), (50, 60)]),     // before the first, apart
            ((70, 80), vec![(10, 20), (30, 40), (50, 60), (70, 80)]), // after the last, apart
            ((60, 70), vec![(10, 20), (30, 40), (50, 70)]),           // touches the last on its right
            ((21, 29), vec![(10, 20), (21, 29), (30, 40), (50, 60)]), // between, apart from both
            ((15, 55), vec![(10, 60)]),                               // overlaps the first and the last
            ((40, 50), vec![(10, 20), (30, 60)]),                     // bridges the last two exactly
            ((0, 10), vec![(0, 20), (30, 40), (50, 60)]),             // touches the first on its left
        ] {
            let mut r = base();
            r.insert(add.0, add.1);
            assert_eq!(r.spans(), want.as_slice(), "insert{add:?}");
            let mut r = base();
            r.extend([add]);
            assert_eq!(r.spans(), want.as_slice(), "extend([{add:?}])");
        }
        let mut r = Ranges::new();
        r.insert(u64::MAX - 8, u64::MAX);
        r.insert(0, 4);
        r.insert(u64::MAX - 20, u64::MAX - 8);
        assert_eq!(r.spans(), &[(0, 4), (u64::MAX - 20, u64::MAX)]);
        assert!(r.contains(u64::MAX - 20, u64::MAX) && !r.contains(u64::MAX - 21, u64::MAX));
    }

    /// Every primitive over a million spans (a hostile TIFF can list that many strips) in a bounded time: each query is a
    /// binary search and the set operations are one merge. A scan from the first span per query is a million times a
    /// million steps and does not end inside the deadline.
    #[test]
    fn ranges_over_a_million_spans_are_not_quadratic() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let n = 1_000_000u64;
            let mut r = Ranges::new();
            r.extend((0..n).rev().map(|i| (i * 16, i * 16 + 8)));
            let mut shifted = Ranges::new();
            shifted.extend((0..n).map(|i| (i * 16 + 4, i * 16 + 12)));
            let mut ok = r.spans().len() as u64 == n && shifted.spans().len() as u64 == n;
            for i in 0..n {
                let a = i * 16;
                ok &= r.contains(a, a + 8) && !r.contains(a, a + 9) && !r.contains(a + 8, a + 9);
                ok &= r.overlaps(a + 7, a + 9) && !r.overlaps(a + 8, a + 16);
            }
            let gaps = r.gaps(0, n * 16);
            ok &= gaps.spans().len() as u64 == n && gaps.total() == n * 8;
            let cut = r.minus(&shifted);
            ok &= cut.total() == n * 4 && cut.spans().len() as u64 == n;
            // a hole list against a loaded list, the way `finish` uses them
            let need = gaps.minus(&shifted);
            ok &= need.total() == n * 4;
            // a range of many spans against a list of one, and the reverse
            let mut all = Ranges::new();
            all.insert(0, n * 16);
            ok &= r.minus(&all).is_empty() && all.minus(&r).total() == n * 8;
            // singly, in ascending order
            let mut grown = Ranges::new();
            for i in 0..200_000u64 {
                grown.insert(i * 16, i * 16 + 8);
            }
            ok &= grown.spans().len() == 200_000;
            let _ = tx.send(ok);
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(60)), Ok(true), "the operations over a million spans are wrong or took over 60 s");
    }

    #[test]
    fn a_plan_of_many_missing_values_is_gathered_in_one_merge() {
        // 200 000 loaded spans with a byte missing between each: every gap wanted once
        let mut loaded = Ranges::new();
        loaded.extend((0..20_000u64).map(|i| (i * 4, i * 4 + 3)));
        let bytes = vec![0u8; 80_000];
        let mut w = Want::new(&bytes, &loaded);
        for i in 0..20_000u64 {
            assert!(!w.want(i * 4 + 2, i * 4 + 4));
        }
        let Some(HeaderPlan::Need(need)) = w.into_plan() else { panic!("a plan") };
        assert_eq!(need.spans().len(), 20_000);
        assert_eq!(need.total(), 20_000);
        assert_eq!(loaded.gaps(0, 12).spans(), &[(3, 4), (7, 8), (11, 12)]);
    }

    #[test]
    fn repeated_wants_of_one_gap_keep_the_buffer_bounded() {
        let loaded = Ranges::new();
        let bytes = vec![0u8; 1000];
        let mut w = Want::new(&bytes, &loaded);
        for _ in 0..100_000 {
            assert!(!w.want(10, 20));
            assert!(w.need.len() <= 64);
        }
        let Some(HeaderPlan::Need(need)) = w.into_plan() else { panic!("a plan") };
        assert_eq!(need.spans(), &[(10, 20)]);
    }

    #[test]
    fn hostile_input_never_panics_and_ends() {
        let mut loaded = Ranges::new();
        for len in [0usize, 1, 8, 15, 16, 200] {
            let bytes = vec![0u8; len];
            loaded.insert(0, len as u64);
            assert!(matches!(header_plan(&bytes, &loaded), HeaderPlan::Whole(_)));
        }
        // an IFD that points at itself, an IFD count past the end, a huge SubIFDs count
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&[0x4a, 0x01, 4, 0, 0xff, 0xff, 0xff, 0x0f, 8, 0, 0, 0]); // SubIFDs, 0x0fffffff values at 8
        tiff.extend_from_slice(&[0x69, 0x87, 4, 0, 1, 0, 0, 0, 8, 0, 0, 0]); // Exif → itself
        tiff.extend_from_slice(&8u32.to_le_bytes()); // next → itself
        let (plan, _, _) = run(&tiff, 4, 0);
        assert!(matches!(plan, HeaderPlan::Whole(_)), "{plan:?}");
        // a CR3 whose `moov` claims more than the file holds: walked as the parser walks it (it
        // stops there), so the plan ends with the little there is, and the probe then fails as
        // it does on the whole file
        let mut cr3 = 24u32.to_be_bytes().to_vec();
        cr3.extend_from_slice(b"ftypcrx \0\0\0\x01crx isom");
        cr3.extend_from_slice(&u32::MAX.to_be_bytes());
        cr3.extend_from_slice(b"moov");
        cr3.resize(4096, 0);
        let (plan, buf, loaded) = run(&cr3, 16, 0);
        assert_eq!(plan, HeaderPlan::Ready);
        assert_eq!(loaded.total(), 24 + 32, "only the two box headers are read");
        assert_eq!(format!("{:?}", crate::probe_info(&buf)), format!("{:?}", crate::probe_info(&cr3)));
        // a RAF whose container lies outside the file
        let mut raf = b"FUJIFILMCCD-RAW 0201FF383501".to_vec();
        raf.resize(160, 0);
        raf[100..104].copy_from_slice(&1000u32.to_be_bytes());
        raf[104..108].copy_from_slice(&1000u32.to_be_bytes());
        assert_eq!(run(&raf, 160, 0).0, HeaderPlan::Whole("RAF raw container"));
    }

    /// An ARW6 header probe reads every tile's headers and the first lines of its data, which lie in the strip a
    /// plan would skip: here the second tile, past a first one of bulk size.
    #[test]
    fn arw6_is_described_from_the_whole_file() {
        use crate::vendor::arw6_testenc::{Qis, arw6_file, one_tile_quantised};
        let (tile, _) = one_tile_quantised(64, 48, 0, Qis::REAL);
        let mut first = tile.clone();
        first.resize(BULK as usize, 0);
        let file = arw6_file(&[(0, 0, 64, 48, first), (64, 0, 64, 48, tile)], 128, 48);
        assert!(crate::probe_info(&file).is_ok());
        assert_eq!(run(&file, 16, 0).0, HeaderPlan::Whole("an ARW6 header probe reads its tiles"));
    }

    /// An IFD whose `SubIFDs` entries would queue 33 million child pointers (8192 entries of
    /// 4096 values apiece, all pointing at the same array) is refused at the walker's pending
    /// cap instead of growing the queue — and the plan reports the whole file, never guessing.
    #[test]
    fn a_subifds_alley_is_refused_at_the_pending_cap() {
        // First read everything, so the walk reaches the directory table itself.
        let n = 8192u32;
        let len = 8 + 2 + (n * 12 + 4 + 4 * 4096) as usize;
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&(n as u16).to_le_bytes());
        let mut entry = |tag: u16, typ: u16, count: u32, value: u32| {
            tiff.extend_from_slice(&tag.to_le_bytes());
            tiff.extend_from_slice(&typ.to_le_bytes());
            tiff.extend_from_slice(&count.to_le_bytes());
            tiff.extend_from_slice(&value.to_le_bytes());
        };
        // header (8) + count field (2) + the {n} numbers and pointer (4), then the value array
        let values_at = (8 + 2u64 + u64::from(n) * 12 + 4) as u32;
        for _ in 0..n {
            entry(t::SUB_IFDS, 4, MAX_CHILDREN as u32, values_at);
        }
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend((1..=4096u32).flat_map(u32::to_le_bytes));
        let mut loaded = Ranges::new();
        loaded.insert(0, len as u64);
        let mut w = Want::new(&tiff, &loaded);
        assert_eq!(walk_tiff(&mut w, 0, &tiff, &[]), Err("too many child IFDs queued to visit"));
    }

    /// A TIFF whose first IFD holds `entries` `SubIFDs` entries of 4096 values apiece, every value 0 (never queued).
    fn zero_subifds_tiff(entries: u32) -> Vec<u8> {
        let values_at = 8 + 2 + entries * 12 + 4;
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&(entries as u16).to_le_bytes());
        for _ in 0..entries {
            for part in [t::SUB_IFDS.to_le_bytes().as_slice(), &4u16.to_le_bytes(), &(MAX_CHILDREN as u32).to_le_bytes(), &values_at.to_le_bytes()] {
                tiff.extend_from_slice(part);
            }
        }
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend(vec![0u8; 4 * MAX_CHILDREN as usize]);
        tiff
    }

    fn walk(tiff: &[u8]) -> Result<Ranges, &'static str> {
        let mut loaded = Ranges::new();
        loaded.insert(0, tiff.len() as u64);
        let mut w = Want::new(tiff, &loaded);
        walk_tiff(&mut w, 0, tiff, &[])
    }

    /// Zero (or repeated) `SubIFDs` values are never queued, so the pending cap does not see them: 8192 entries of 4096
    /// of them are 33 million reads, and a thousand directories of those 3.4e10. The total is bounded: 16 entries (65,536
    /// values) are walked, a 17th is refused.
    #[test]
    fn subifds_values_that_are_never_queued_are_still_bounded_in_all() {
        assert!(walk(&zero_subifds_tiff(16)).is_ok());
        assert_eq!(walk(&zero_subifds_tiff(17)), Err("too many SubIFDs values to walk"));
        assert_eq!(walk(&zero_subifds_tiff(8192)), Err("too many SubIFDs values to walk"));
    }

    /// A chain of IFDs of 8192 entries each: 8 (65,536 entries) are walked, a 9th is refused.
    #[test]
    fn entries_in_all_directories_are_bounded() {
        let chain = |ifds: u32| {
            let n = 8192u32;
            let ifd_len = 2 + n * 12 + 4;
            let mut tiff = b"II*\0\x08\0\0\0".to_vec();
            for k in 0..ifds {
                tiff.extend_from_slice(&(n as u16).to_le_bytes());
                for _ in 0..n {
                    for part in [t::MAKE.to_le_bytes().as_slice(), &2u16.to_le_bytes(), &1u32.to_le_bytes(), &0u32.to_le_bytes()] {
                        tiff.extend_from_slice(part);
                    }
                }
                let next = if k + 1 < ifds { 8 + (k + 1) * ifd_len } else { 0 };
                tiff.extend_from_slice(&next.to_le_bytes());
            }
            tiff
        };
        assert!(walk(&chain(8)).is_ok());
        assert_eq!(walk(&chain(9)), Err("too many IFD entries to walk"));
    }

    /// The walk's TIFF bounds are the reader's own defaults, not copies of them.
    #[test]
    fn the_walks_bounds_are_the_readers_defaults() {
        let d = lcc_tiff::ParseOptions::default();
        assert_eq!(MAX_IFDS, d.max_ifds);
        assert_eq!(MAX_ENTRIES, d.max_entries as u64);
        assert_eq!(MAX_TOTAL_ENTRIES, d.max_entries_total as u64);
        // the SubIFDs values total has no reader counterpart: it is the entry total, and a single entry may hold up to
        // the per-entry cap of them
        assert_eq!(MAX_TOTAL_CHILD_VALUES, MAX_TOTAL_ENTRIES);
        const { assert!(MAX_CHILDREN <= MAX_TOTAL_CHILD_VALUES) };
    }

    /// A chain of `ifds` one-entry directories.
    fn short_chain(ifds: u32) -> Vec<u8> {
        let ifd_len = 2 + 12 + 4;
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        for k in 0..ifds {
            tiff.extend_from_slice(&1u16.to_le_bytes());
            for part in [t::MAKE.to_le_bytes().as_slice(), &2u16.to_le_bytes(), &1u32.to_le_bytes(), &0u32.to_le_bytes()] {
                tiff.extend_from_slice(part);
            }
            let next = if k + 1 < ifds { 8 + (k + 1) * ifd_len } else { 0 };
            tiff.extend_from_slice(&next.to_le_bytes());
        }
        tiff
    }

    /// The reader stops at 1024 directories ("IFD count"), in its own visiting order (a directory's children before the
    /// chain's next one); this walk visits in another, so past the cap it cannot say which directories the reader read.
    /// It used to skip the rest and let the plan say Ready: 1024 are walked, a 1025th is an error and so a whole-file plan.
    #[test]
    fn directories_in_all_are_bounded_like_the_reader() {
        assert!(walk(&short_chain(MAX_IFDS as u32)).is_ok());
        assert_eq!(walk(&short_chain(MAX_IFDS as u32 + 1)), Err("too many IFDs to walk"));
        // and the reader does fail on the same file
        let over = short_chain(MAX_IFDS as u32 + 1);
        assert_eq!(lcc_tiff::Tiff::parse(&over).map(|t| t.ifds.len()), Ok(MAX_IFDS), "the reader stops at its cap and keeps the first 1024");
        let (plan, _, _) = run(&over, over.len(), 0);
        assert_eq!(plan, HeaderPlan::Whole("too many IFDs to walk"));
    }

    /// One `SubIFDs` entry holding `count` zero values.
    fn one_subifds_entry(count: u32) -> Vec<u8> {
        let values_at = 8 + 2 + 12 + 4;
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&1u16.to_le_bytes());
        for part in [t::SUB_IFDS.to_le_bytes().as_slice(), &4u16.to_le_bytes(), &count.to_le_bytes(), &(values_at as u32).to_le_bytes()] {
            tiff.extend_from_slice(part);
        }
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend(vec![0u8; 4 * count as usize]);
        tiff
    }

    /// A `SubIFDs` list longer than the per-entry cap is refused, not cut short: the walk used to look at the first
    /// 4096 values and say nothing of the rest, and its total budget never saw them.
    #[test]
    fn a_subifds_list_is_refused_past_the_per_entry_cap_not_truncated() {
        assert!(walk(&one_subifds_entry(MAX_CHILDREN as u32)).is_ok());
        assert_eq!(walk(&one_subifds_entry(MAX_CHILDREN as u32 + 1)), Err("too many SubIFDs values in one entry to walk"));
    }

    /// An IFD whose one `SubIFDs` entry lists `children` distinct offsets (each at zero bytes: a directory that reads
    /// as empty, but is visited), with a next-IFD pointer to one more distinct offset when `next`.
    fn tiff_with_children(children: u32, next: bool) -> Vec<u8> {
        let values_at = 8 + 2 + 12 + 4;
        let pad = values_at + 4 * children;
        let next_at = if next { pad + 2 * children + 2 } else { 0 };
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&1u16.to_le_bytes());
        for part in [t::SUB_IFDS.to_le_bytes().as_slice(), &4u16.to_le_bytes(), &children.to_le_bytes(), &values_at.to_le_bytes()] {
            tiff.extend_from_slice(part);
        }
        tiff.extend_from_slice(&next_at.to_le_bytes());
        tiff.extend((0..children).flat_map(|i| (pad + 2 * i).to_le_bytes()));
        tiff.resize(tiff.len() + 2 * children as usize + 16, 0);
        tiff
    }

    /// The pending-offset queue holds as many directories as the walk may visit (`MAX_PENDING` = `MAX_IFDS`) and refuses a
    /// push past that: with the directory itself, 1023 children are the most that fit the visit cap, 1024 children queue
    /// whole and then exceed the visit cap, 1025 are refused at the queue.
    #[test]
    fn the_pending_queue_is_refused_at_its_cap_for_children() {
        let k = MAX_PENDING as u32;
        assert!(walk(&tiff_with_children(k - 1, false)).is_ok(), "{} children: {} directories", k - 1, k);
        assert_eq!(walk(&tiff_with_children(k, false)), Err("too many IFDs to walk"), "{k} children fit the queue, not the visits");
        assert_eq!(walk(&tiff_with_children(k + 1, false)), Err("too many child IFDs queued to visit"), "{} children", k + 1);
    }

    /// The next-IFD pointer is queued under the same cap: after `MAX_PENDING` children are pending, a directory's own
    /// chain pointer is the push that is refused.
    #[test]
    fn the_pending_queue_is_refused_at_its_cap_for_the_next_directory() {
        let k = MAX_PENDING as u32;
        assert!(walk(&tiff_with_children(k - 2, true)).is_ok(), "{} children and a next: {} directories", k - 2, k);
        assert_eq!(walk(&tiff_with_children(k - 1, true)), Err("too many IFDs to walk"), "the next fits the queue, not the visits");
        assert_eq!(walk(&tiff_with_children(k, true)), Err("too many child IFDs queued to visit"), "{k} children pending and a next");
    }

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn full_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        bx(kind, &[&[0u8; 4][..], body].concat())
    }

    /// A CR3 with `free` boxes after its `ftyp` (top-level boxes: `free + 1`).
    fn cr3_with_boxes(free: usize) -> Vec<u8> {
        let mut file = bx(b"ftyp", b"crx \0\0\0\x01crx isom");
        for _ in 0..free {
            file.extend(bx(b"free", &[]));
        }
        file
    }

    /// The top-level box loop stops at 4096 boxes; a file with more is the whole file, not a Ready plan that never
    /// looked at what follows (`parse_cr3` budgets 4096 boxes in all, so it has stopped there too).
    #[test]
    fn a_cr3_with_more_top_level_boxes_than_the_walk_reads_is_whole() {
        let at = cr3_with_boxes(MAX_BOXES - 1);
        assert_eq!(run(&at, at.len(), 0).0, HeaderPlan::Ready, "exactly {MAX_BOXES} boxes");
        let over = cr3_with_boxes(MAX_BOXES);
        assert_eq!(run(&over, over.len(), 0).0, HeaderPlan::Whole("too many CR3 boxes"), "{} boxes", MAX_BOXES + 1);
    }

    /// The walk's box cap is the parser's: `parse_cr3` reads the first 4096 top-level boxes and no more (here the XMP
    /// `uuid` box as the 4096th is found, as the 4097th it is not), and the plan calls the whole file a file with a
    /// 4097th box. The plan's loop relies on the first to say the second.
    #[test]
    fn the_cr3_box_cap_is_the_parsers() {
        assert_eq!(MAX_BOXES, 4096);
        let xmp = |free: usize| {
            let mut file = cr3_with_boxes(free);
            file.extend(bx(b"uuid", &[XMP_UUID.as_slice(), b"<x/>"].concat()));
            file
        };
        let at = xmp(4094);
        assert_eq!(parse_cr3(&at).unwrap().xmp, Some(b"<x/>".as_slice()), "the 4096th box is read");
        let past = xmp(4095);
        assert_eq!(parse_cr3(&past).unwrap().xmp, None, "the 4097th is not");
        assert_eq!(run(&at, at.len(), 0).0, HeaderPlan::Ready);
        assert_eq!(run(&past, past.len(), 0).0, HeaderPlan::Whole("too many CR3 boxes"));
    }

    /// The cap is hit only when the loop consumed 4096 whole boxes and another follows: a 4096th box whose header cannot
    /// be read (or is not loaded yet) ended the loop for another reason and the plan says that, not "too many boxes".
    #[test]
    fn a_cr3_whose_4096th_box_is_malformed_or_not_loaded_is_not_too_many_boxes() {
        let mut file = cr3_with_boxes(MAX_BOXES - 2);
        let at = file.len();
        // a size smaller than its own header, then more bytes (so another box could follow, were it readable)
        file.extend_from_slice(&[0, 0, 0, 4, b'f', b'r', b'e', b'e']);
        file.extend(vec![0u8; 64]);
        let plan = run(&file, file.len(), 0).0;
        assert_ne!(plan, HeaderPlan::Whole("too many CR3 boxes"), "{plan:?}");
        // the same boxes with nothing loaded past the 4095th: the plan asks for the 4096th's header
        let mut loaded = Ranges::new();
        loaded.insert(0, at as u64);
        let mut buf = vec![0u8; file.len()];
        buf[..at].copy_from_slice(&file[..at]);
        let plan = header_plan(&buf, &loaded);
        assert!(matches!(&plan, HeaderPlan::Need(r) if r.overlaps(at as u64, at as u64 + 8)), "{plan:?}");
        // and a whole 4096th box with a 4097th after it is the cap
        let mut whole = cr3_with_boxes(MAX_BOXES - 1);
        whole.extend(bx(b"free", &[]));
        assert_eq!(run(&whole, whole.len(), 0).0, HeaderPlan::Whole("too many CR3 boxes"));
    }

    /// A CR3 whose one raw track (6888 x 4546, 14-bit RGGB lossless, 216-byte header) has a 16-byte sample at 4096, with its
    /// `CMP1` coding descriptor when `cmp1`.
    fn cr3_with_raw_track(cmp1: bool) -> Vec<u8> {
        let mut cmp1_body = vec![0u8; 52];
        cmp1_body[0..2].copy_from_slice(&0xff00u16.to_be_bytes());
        cmp1_body[2..4].copy_from_slice(&48u16.to_be_bytes());
        cmp1_body[4..6].copy_from_slice(&0x100u16.to_be_bytes());
        for (at, value) in [(8, 6888u32), (12, 4546), (16, 3444), (20, 4546), (28, 216)] {
            cmp1_body[at..at + 4].copy_from_slice(&value.to_be_bytes());
        }
        cmp1_body[24] = 14;
        cmp1_body[25] = 0x40;
        let mut entry = vec![0u8; 82];
        entry[24..26].copy_from_slice(&6888u16.to_be_bytes());
        entry[26..28].copy_from_slice(&4546u16.to_be_bytes());
        if cmp1 {
            entry.extend(bx(b"CMP1", &cmp1_body));
        }
        let mut stsd = 1u32.to_be_bytes().to_vec();
        stsd.extend(bx(b"CRAW", &entry));
        let stsz = [0u32, 1, 16].into_iter().flat_map(u32::to_be_bytes).collect::<Vec<_>>();
        let mut co64 = 1u32.to_be_bytes().to_vec();
        co64.extend(4096u64.to_be_bytes());
        let stbl = [full_box(b"stsd", &stsd), full_box(b"stsz", &stsz), full_box(b"co64", &co64)].concat();
        let mut file = bx(b"ftyp", b"crx \0\0\0\x01crx isom");
        file.extend(bx(b"moov", &bx(b"trak", &bx(b"mdia", &bx(b"minf", &bx(b"stbl", &stbl))))));
        file.resize(4096 + 512, 0);
        file
    }

    /// A CR3 whose raw track names a coding descriptor whose headers cannot be read (a sample shorter than the header it
    /// declares) is the whole file: the plan used to carry on with no coding-header ranges and say Ready.
    #[test]
    fn a_cr3_whose_coding_headers_cannot_be_read_is_whole() {
        let file = cr3_with_raw_track(true);
        let cr3 = parse_cr3(&file).expect("a CR3");
        let track = crate::vendor::cr3::main_track(&cr3.tracks).expect("the raw track");
        let coding = track.compression(&file).expect("its coding descriptor");
        assert_eq!(track.data, Some((4096, 16)));
        assert!(crate::vendor::crx::header_ranges(&file[4096..4112], &coding).is_err(), "the premise: its headers cannot be read");
        assert_eq!(run(&file, file.len(), 0).0, HeaderPlan::Whole("CRX coding headers"));
    }

    /// A raw track whose coding descriptor (`CMP1`) is missing, or present but not one the parser reads, is the whole file
    /// too, where the plan used to skip the track's coding headers and say Ready.
    #[test]
    fn a_cr3_whose_raw_track_has_no_readable_coding_descriptor_is_whole() {
        let file = cr3_with_raw_track(false);
        let cr3 = parse_cr3(&file).expect("a CR3");
        let track = crate::vendor::cr3::main_track(&cr3.tracks).expect("the raw track is found without its descriptor");
        assert!(track.data.is_some() && track.compression(&file).is_none(), "the premise");
        assert_eq!(run(&file, file.len(), 0).0, HeaderPlan::Whole("CR3 coding descriptor"));
        // a descriptor that is there but cut short: the parser has none either
        let mut short = cr3_with_raw_track(true);
        let at = short.windows(4).position(|w| w == b"CMP1").expect("the descriptor");
        short[at..at + 4].copy_from_slice(b"CMPx");
        assert_eq!(run(&short, short.len(), 0).0, HeaderPlan::Whole("CR3 coding descriptor"));
    }

    /// A DCT JPEG's first bytes (SOI and a baseline frame header) and filler: `n` bytes in all.
    fn jpeg_of(n: usize) -> Vec<u8> {
        let mut j = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 8, 0, 1, 0, 1, 1, 1, 0x11, 0];
        j.resize(n, 0x55);
        j
    }

    const K: u64 = 1024;

    /// A TIFF of one directory pointing a `JPEGInterchangeFormat` at `at` for `len` bytes, in a file padded to `size`.
    fn interchange_file(at: u64, len: u64, size: usize) -> Vec<u8> {
        use lcc_tiff::{IfdBuilder, TiffWriter, Value};
        let mut ifd = IfdBuilder::new();
        ifd.set(t::JPEG_INTERCHANGE_FORMAT, Value::Long(vec![at as u32]));
        ifd.set(t::JPEG_INTERCHANGE_FORMAT_LENGTH, Value::Long(vec![len as u32]));
        let mut file = TiffWriter::default().write(&[ifd]).expect("a TIFF");
        file.resize(size, 0);
        file
    }

    fn ranges(spans: &[(u64, u64)]) -> Ranges {
        let mut r = Ranges::new();
        r.extend(spans.iter().copied());
        r
    }

    /// A preview source whose first bytes lie outside the holes and are not loaded is not judged over zeros (which read as not
    /// a JPEG, so held back): they are what the plan still needs (`unread`, so the plan is not Ready); once they are loaded the
    /// source is judged from them and kept whole.
    #[test]
    fn a_source_head_that_is_not_loaded_is_asked_for_not_judged() {
        let (at, len) = (100 * K, 200 * K);
        let mut file = interchange_file(at, len, 800 * K as usize);
        let jpeg = jpeg_of(len as usize);
        file[at as usize..(at + len) as usize].copy_from_slice(&jpeg);
        // the source [100K, 300K) overlaps the hole [200K, 700K) and its head [100K, 164K) does not
        let holes = ranges(&[(200 * K, 700 * K)]);
        let mut loaded = ranges(&[(0, 4 * K)]);
        let mut buf = vec![0u8; file.len()];
        buf[..4 * K as usize].copy_from_slice(&file[..4 * K as usize]);
        let tiff = Tiff::parse(&buf).expect("the directory is loaded");
        let cut = previews_cut_by(&tiff, &buf, &loaded, &holes, None).expect("a decision");
        assert!(cut.keep.is_empty(), "nothing is kept over zeros: {:?}", cut.keep);
        assert_eq!(cut.unread, ranges(&[(at, at + HEAD)]), "the head is what is still needed");
        // loaded: judged from it, a displayable picture is kept whole
        buf[at as usize..(at + HEAD) as usize].copy_from_slice(&file[at as usize..(at + HEAD) as usize]);
        loaded.insert(at, at + HEAD);
        let cut = previews_cut_by(&tiff, &buf, &loaded, &holes, None).expect("a decision");
        assert_eq!(cut, Cut { keep: ranges(&[(at, at + len)]), unread: Ranges::new() });
        // a head that is loaded and not a JPEG is held back, not asked for again
        buf[at as usize..(at + 16) as usize].fill(0);
        let cut = previews_cut_by(&tiff, &buf, &loaded, &holes, None).expect("a decision");
        assert_eq!(cut, Cut::default());
    }

    /// The bytes the sources were found from (here a maker note) that are not loaded are `unread`, as the sources they would
    /// show have not been seen; in a hole they are sample data a preview cannot be found in, and the plan is the whole file.
    #[test]
    fn the_bytes_the_sources_were_found_from_are_loaded_or_the_plan_is_whole() {
        use lcc_tiff::{IfdBuilder, TiffWriter, Value};
        // a plain maker note: one directory with an interchange pointer
        let mut note = 2u16.to_le_bytes().to_vec();
        for (tag, v) in [(t::JPEG_INTERCHANGE_FORMAT, 100 * K as u32), (t::JPEG_INTERCHANGE_FORMAT_LENGTH, 4000)] {
            note.extend([tag.to_le_bytes().to_vec(), 4u16.to_le_bytes().to_vec(), 1u32.to_le_bytes().to_vec(), v.to_le_bytes().to_vec()].concat());
        }
        note.extend(0u32.to_le_bytes());
        let mut exif = IfdBuilder::new();
        exif.set(t::MAKER_NOTE, Value::Undefined(note));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set_child(t::EXIF_IFD, exif);
        let mut file = TiffWriter::default().write(&[ifd0]).expect("a TIFF");
        let tiff = Tiff::parse(&file).expect("the file");
        let e = tiff.exif().and_then(|e| e.get(t::MAKER_NOTE)).expect("the note");
        let (note_at, note_end) = (e.offset, e.offset + e.count() as u64);
        file.resize(800 * K as usize, 0);
        let all = ranges(&[(0, file.len() as u64)]);
        // the note loaded, with no hole near it: found, and its source (outside the holes) needs nothing
        let holes = ranges(&[(200 * K, 700 * K)]);
        let cut = previews_cut_by(&tiff, &file, &all, &holes, None).expect("a decision");
        assert_eq!(cut, Cut::default());
        // the note not loaded (its bytes zero in the buffer): asked for
        let mut buf = file.clone();
        buf[note_at as usize..note_end as usize].fill(0);
        let loaded = ranges(&[(0, note_at), (note_end, file.len() as u64)]);
        let cut = previews_cut_by(&tiff, &buf, &loaded, &holes, None).expect("a decision");
        assert_eq!(cut.unread, ranges(&[(note_at, note_end)]), "the note's bytes are needed");
        // the note in a hole: not a place the sources are found in
        let in_hole = ranges(&[(note_at, note_end)]);
        assert_eq!(previews_cut_by(&tiff, &file, &all, &in_hole, None), Err("a preview source found in sample data"));
    }

    /// A Hasselblad's uncompressed RGB strips are the preview its reader wraps as a TIFF: a hole over them keeps them whole for
    /// a plain CFA TIFF, and for no other format.
    #[test]
    fn a_plain_cfa_tiffs_rgb_strips_are_kept_when_a_hole_cuts_them() {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};
        let mut ifd = IfdBuilder::new();
        ifd.set(t::IMAGE_WIDTH, Value::Long(vec![8]));
        ifd.set(t::IMAGE_LENGTH, Value::Long(vec![4]));
        ifd.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::RGB]));
        ifd.set(t::COMPRESSION, Value::Short(vec![t::compression::NONE]));
        ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
        ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
        ifd.set_image(ImageData::Strips { rows_per_strip: 4, strips: vec![vec![0x42u8; 8 * 4 * 3]] });
        let file = TiffWriter::default().write(&[ifd]).expect("a TIFF");
        let tiff = Tiff::parse(&file).expect("the file");
        let chunk = tiff.ifds[0].image().expect("an image").chunks(file.len() as u64)[0];
        let all = ranges(&[(0, file.len() as u64)]);
        let holes = ranges(&[(chunk.offset + 4, chunk.offset + chunk.len)]);
        let cut = previews_cut_by(&tiff, &file, &all, &holes, Some(RawFormat::CfaTiff)).expect("a decision");
        assert_eq!(cut.keep, ranges(&[(chunk.offset, chunk.offset + chunk.len)]));
        for other in [None, Some(RawFormat::Dng)] {
            assert_eq!(previews_cut_by(&tiff, &file, &all, &holes, other).expect("a decision").keep, Ranges::new(), "{other:?}");
        }
    }
}

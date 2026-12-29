//! What a raw file of linear RGB samples (no mosaic) was made by, as far as its noise is concerned: which of the merges
//! whose noise structure is known ([`LinearSource`]), if any.
//!
//! The answer is read from the file alone ([`linear_source`] takes its bytes and nothing else), never from a photo's
//! edit: turning a photo in the app changes its settings, not the file, so it cannot change the answer.
//!
//! - **NEFX**: its raw image's own signature.
//! - **Pixel-shift merge**: its provenance block ([`crate::merge_provenance`]).
//! - **Photo Merge with a marker** ([`MergeMarker`]): what the marker says.
//! - **Photo Merge without one** (every file written before the marker existed): `xmp:CreatorTool` says Photo Merge, but
//!   not which. An HDR merge has floating-point samples, a panorama and a focus stack 16-bit integers. Of the last
//!   two only a focus stack keeps its reference frame's opcodes (lens corrections) and orientation; a panorama is written
//!   upright, with no opcode. An integer file with either is a focus stack.
//!
//! **Known limit.** An integer merge without a marker, upright and without opcodes, is taken for a panorama. It can also
//! be a focus stack of upright frames whose lens has no correction data; nothing in the file tells the two apart.
//!
//! Everything else is `None`, and its noise is measured as before: focus stacks, merges of rendered photos (JPEG, TIFF),
//! of sensors that are not Bayer, or at a reduced size, and linear DNGs of other software.

use lcc_tiff::tags as t;
use lcc_tiff::{Ifd, Tiff};

use crate::merge_provenance::{self, MAX_PACKET_BYTES, Provenance};

/// A linear RGB raw whose noise structure is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinearSource {
    /// The camera maker's merged pixel-shift file.
    Nefx,
    /// The app's own pixel-shift merge, plain or registered.
    PixelShift,
    /// Photo Merge, HDR (also an HDR panorama without a marker).
    Hdr,
    /// Photo Merge, HDR panorama.
    HdrPanorama,
    /// Photo Merge, panorama.
    Panorama,
}

/// The results Photo Merge writes as linear DNGs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeResult {
    Hdr,
    HdrPanorama,
    Panorama,
    FocusStack,
}

impl MergeResult {
    const ALL: [MergeResult; 4] = [MergeResult::Hdr, MergeResult::HdrPanorama, MergeResult::Panorama, MergeResult::FocusStack];

    fn name(self) -> &'static str {
        match self {
            MergeResult::Hdr => "hdr",
            MergeResult::HdrPanorama => "hdrPanorama",
            MergeResult::Panorama => "panorama",
            MergeResult::FocusStack => "focusStack",
        }
    }
}

/// What a Photo Merge result is, as an XMP block inside the DNG (namespace [`MergeMarker::ns`], prefix `lcmg`):
///
/// ```xml
/// <rdf:Description rdf:about="" xmlns:lcmg="<homepage>/ns/photomerge/1.0/"
///     lcmg:Version="1" lcmg:Result="panorama" lcmg:Sources="bayer" lcmg:Scale="1"/>
/// ```
///
/// `Sources` is `bayer` when every merged photo was a Bayer mosaic demosaiced at its full size, else `other`. `Scale` is
/// the result's pixels per source pixel. A value this version does not know makes the noise structure unknown, never the
/// file unreadable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MergeMarker {
    pub result: MergeResult,
    pub bayer: bool,
    pub scale: f32,
}

/// The marker's version. A reader takes a newer one for a marker it does not understand.
const MARKER_VERSION: u32 = 1;
/// Results per source pixel (one axis) between which a merge counts as made at its sources' size. Below it the result was
/// shrunk, above it enlarged, and the noise's structure is another one.
const FULL_SCALE: std::ops::RangeInclusive<f32> = 0.9..=1.1;

impl MergeMarker {
    pub fn ns() -> String {
        format!("{}/ns/photomerge/1.0/", lcc_brand::HOMEPAGE.trim_end_matches('/'))
    }

    /// `packet` with the marker in it, as a description of its own (a packet with no `rdf:RDF` comes back unchanged).
    pub fn add_to_packet(&self, packet: &str) -> String {
        let Some(at) = packet.rfind("</rdf:RDF>") else { return packet.to_string() };
        let (before, after) = packet.split_at(at);
        format!(
            "{before}<rdf:Description rdf:about=\"\" xmlns:lcmg=\"{}\" lcmg:Version=\"{MARKER_VERSION}\" lcmg:Result=\"{}\" lcmg:Sources=\"{}\" lcmg:Scale=\"{}\"/>{after}",
            MergeMarker::ns(),
            self.result.name(),
            if self.bayer { "bayer" } else { "other" },
            self.scale
        )
    }
}

/// A packet's marker.
enum Marked {
    /// None: a file from before the marker, or of other software.
    No,
    /// One this version cannot use (a newer version's, a damaged one).
    Unknown,
    Yes(MergeMarker),
}

fn marker(packet: &[u8], xmp: &lcc_meta::XmpData) -> Marked {
    let ns = MergeMarker::ns();
    if !packet.windows(ns.len()).any(|w| w == ns.as_bytes()) {
        return Marked::No;
    }
    let get = |name: &str| xmp.properties.get(name).and_then(|v| v.first()).map(|v| v.trim());
    let read = || {
        let version: u32 = get("lcmg:Version")?.parse().ok()?;
        let result = get("lcmg:Result")?;
        let result = MergeResult::ALL.into_iter().find(|r| r.name() == result)?;
        let scale: f32 = get("lcmg:Scale")?.parse().ok()?;
        (version == MARKER_VERSION).then_some(MergeMarker { result, bayer: get("lcmg:Sources")? == "bayer", scale })
    };
    read().map_or(Marked::Unknown, Marked::Yes)
}

/// The `xmp:CreatorTool` of a Photo Merge result.
pub fn photo_merge_software() -> String {
    format!("{} Photo Merge", lcc_brand::DISPLAY_NAME)
}

/// Which merge of known noise structure the raw file `file` is ([`LinearSource`]), from the file's own bytes.
pub fn linear_source(file: &[u8]) -> Option<LinearSource> {
    let tiff = Tiff::parse(file).ok()?;
    let ifd0 = tiff.ifds.first()?;
    if !ifd0.contains(t::DNG_VERSION) {
        return crate::vendor::nefx::raw_ifd(&tiff).map(|_| LinearSource::Nefx);
    }
    let raw = crate::dng::raw_ifd(&tiff)?;
    if raw.u16(t::PHOTOMETRIC) != Some(t::photometric::LINEAR_RAW) || raw.u16(t::SAMPLES_PER_PIXEL) != Some(3) {
        return None;
    }
    let packet = ifd0.bytes(t::XMP).filter(|p| p.len() <= MAX_PACKET_BYTES)?;
    if merge_provenance::is_marked(packet) {
        return Provenance::from_bytes(packet).map(|_| LinearSource::PixelShift);
    }
    photo_merge(&tiff, ifd0, raw, packet)
}

fn photo_merge(tiff: &Tiff, ifd0: &Ifd, raw: &Ifd, packet: &[u8]) -> Option<LinearSource> {
    let xmp = lcc_meta::parse_xmp(&String::from_utf8_lossy(packet)).ok()?;
    let marked = marker(packet, &xmp);
    if matches!(marked, Marked::No) && xmp.metadata.software.as_deref() != Some(photo_merge_software().as_str()) {
        return None;
    }
    // a merge of photos that were already rendered has no sensor's noise
    if crate::color::is_rendered_rgb(&crate::dng::color_data(ifd0, raw, tiff.order)) {
        return None;
    }
    match marked {
        Marked::Unknown => None,
        Marked::Yes(m) if !m.bayer || !FULL_SCALE.contains(&m.scale) => None,
        Marked::Yes(m) => match m.result {
            MergeResult::Hdr => Some(LinearSource::Hdr),
            MergeResult::HdrPanorama => Some(LinearSource::HdrPanorama),
            MergeResult::Panorama => Some(LinearSource::Panorama),
            MergeResult::FocusStack => None,
        },
        Marked::No => unmarked(ifd0, raw),
    }
}

/// A Photo Merge result from before the marker (see the module docs for the rule and its limit).
fn unmarked(ifd0: &Ifd, raw: &Ifd) -> Option<LinearSource> {
    // the one maker of sensors with another mosaic than Bayer (its Bayer bodies are left out with them)
    if ifd0.string(t::MAKE).is_some_and(|m| m.to_ascii_uppercase().contains("FUJIFILM")) {
        return None;
    }
    const FLOAT: u16 = 3;
    match raw.u16(t::SAMPLE_FORMAT).unwrap_or(1) {
        FLOAT => Some(LinearSource::Hdr),
        // IFD 0's own tag, where the merge wrote it: not the XMP's, which editors fill in
        _ if ifd0.u16(t::ORIENTATION).unwrap_or(1) != 1 || has_opcodes(raw) => None,
        _ => Some(LinearSource::Panorama),
    }
}

/// Whether the raw image declares any `OpcodeList3` operation, readable or not.
fn has_opcodes(raw: &Ifd) -> bool {
    raw.bytes(t::OPCODE_LIST_3).map(crate::opcodes::parse_list_report).is_some_and(|(ops, unread)| !ops.is_empty() || unread > 0)
}

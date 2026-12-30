//! Real files: probing (dimensions + metadata for import) and loading (decode → linear Rec.2020,
//! oriented, downscaled to the requested level). Standard formats go through `lcc-codecs`,
//! camera raws through `lcc-raw` (demosaic + DNG colour model).

use std::sync::Arc;

use lcc_catalog::{MediaKind, Meta};
use lcc_color::cct::xy_to_temp_tint;
use lcc_geom::Orientation;
use lcc_pipeline::SourceInfo;
use lcc_pipeline::sensor_noise::{LinearNoise, LinearSamples, Structure};
use lcc_raster::Rgb32f;
use lcc_raster::resample::{Filter, fit};
use lcc_raw::linear_source::LinearSource;

use crate::media::{DenoiseSpec, FileLoader, FileProbe, LoadOptions, PairLoader, PreviewLoader, ProbeInfo, ReducedLoader};

fn serial_of(s: &Option<String>) -> String {
    s.as_deref().map(str::trim).unwrap_or_default().chars().take(lcc_meta::MAX_SERIAL).collect()
}

/// Set when the lens is named by the maker note alone ([`lcc_catalog::Meta::profile_lens`]).
fn maker_lens_of(m: &lcc_meta::Metadata) -> Option<lcc_catalog::MakerLens> {
    let name = m.maker_note_lens.clone().filter(|_| m.lens_model.is_none())?;
    Some(lcc_catalog::MakerLens { name, profile_name: m.lens_spec.and_then(lcc_meta::lens_spec_name).unwrap_or_default() })
}

/// A number read from a file as the `f32` the catalog keeps, when that is a finite number: a finite `f64` past
/// `f32::MAX` (a Double-typed Exif focal length, `<exif:FocalLength>1e300`) rounds to an infinity under `as`, which the
/// catalog refuses, and an import is one operation for every photo in it, so one such file would fail them all. `None`
/// for it, and for an infinity or NaN.
fn finite_f32(v: f64) -> Option<f32> {
    let f = v as f32;
    f.is_finite().then_some(f)
}

/// What Lightroom writes for a lens the camera knew nothing of: one without electrical contacts, like a manual-focus
/// Nikon AI or AI-S lens. Such a lens has no name here, as when its file is read (`lcc_meta::lens_spec_name`).
const LIGHTROOM_UNKNOWN_LENS: &str = "0.0 mm f/0.0";
pub(crate) fn meta_of(m: &lcc_meta::Metadata) -> (Meta, Option<String>) {
    // the camera's own wording: `1/250`, `1/3`, `0.4`, `0.3571`, `1.3″` (issue #1619: rounding `1/0.4` to `1/2`
    // both showed and exported the wrong time); the exact time is kept beside it for export (upstream #1692)
    let exposure_time = m.exposure_time.filter(|t| t.is_finite() && *t > 0.0);
    let shutter = exposure_time.and_then(lcc_meta::exposure_display_of).unwrap_or_default();
    let camera_make = m.make.clone().unwrap_or_default();
    let camera_model = m.model.clone().unwrap_or_default();
    let meta = Meta {
        camera: lcc_catalog::camera_label(&camera_make, &camera_model),
        camera_make,
        camera_model,
        camera_serial: serial_of(&m.serial_number),
        maker_serial: serial_of(&m.maker_note_serial),
        lens_make: m.lens_make.clone().unwrap_or_default(),
        // (a camera that writes no lens name, like Nikon's DSLRs, still says what range the lens covers)
        lens: m.lens_name().filter(|n| n.trim() != LIGHTROOM_UNKNOWN_LENS).unwrap_or_default(),
        maker_lens: maker_lens_of(m),
        focal_mm: m.focal_length.and_then(finite_f32),
        aperture: m.f_number.and_then(finite_f32),
        shutter,
        exposure_time,
        iso: m.iso.or(m.maker_note_iso),
        flash: m.flash.as_ref().map(|f| f.fired),
        exposure_bias: m.exposure_bias.and_then(finite_f32),
        lens_range: m.lens_spec.map(|s| (s[0] as f32, s[1] as f32)).filter(|(a, b)| a.is_finite() && b.is_finite() && *a > 0.0 && *b >= *a),
        location: m.sublocation.clone().unwrap_or_default(),
        city: m.city.clone().unwrap_or_default(),
        state: m.state.clone().unwrap_or_default(),
        country: m.country.clone().unwrap_or_default(),
        country_code: m.country_code.clone().unwrap_or_default(),
        alt_text: m.alt_text.clone().unwrap_or_default(),
        extended_description: m.extended_description.clone().unwrap_or_default(),
        gps: m.gps.as_ref().map(|g| (g.latitude, g.longitude)),
        gps_removed: None,
        title: m.title.clone().unwrap_or_default(),
        headline: m.headline.clone().unwrap_or_default(),
        caption: m.caption.clone().unwrap_or_default(),
        description_writer: m.description_writer.clone().unwrap_or_default(),
        category: m.category.clone().unwrap_or_default(),
        supplemental_categories: m.supplemental_categories.clone(),
        subject_code: m.subject_code.clone(),
        copyright: m.copyright.clone().unwrap_or_default(),
        copyright_status: lcc_catalog::CopyrightStatus::from_marked(m.copyright_marked),
        usage_terms: m.usage_terms.clone().unwrap_or_default(),
        copyright_url: m.copyright_url.clone().unwrap_or_default(),
        creator: m.artist.clone().unwrap_or_default(),
        contact: m.contact.clone(),
        // paths from `lr:hierarchicalSubject`, names from `dc:subject` that aren't their levels
        keywords: lcc_catalog::keywords::from_file(&m.keywords, &m.hierarchical_keywords),
        regions: m.regions.clone(),
        focus: m.focus.clone(),
        source_colour: None,
        image_number: m.image_number,
        mechanical_shutter_count: m.mechanical_shutter_count,
        camera_notes: m.camera_notes.clone(),
    };
    (meta, m.capture_time.as_ref().map(|d| d.to_iso()))
}

/// The longest camera, lens or maker name taken from a catalog's packet, in characters.
const MAX_PACKET_NAME: usize = 256;

/// Give a new record the camera, lens and exposure that the packet a Lightroom catalog keeps for its photo states, as a
/// probe of the file would put them; what the packet doesn't state stays. The times and ISO in it can be rounded, and a lens
/// can be named by its range alone: reading the original puts that right ([`crate::cmd::convert::fill_missing_meta`]).
/// The serial number comes from the catalog's own table ([`crate::lightroom_catalog::EXIF_CAMERA_SERIAL`]).
pub(crate) fn camera_from_packet(m: &mut Meta, packet: &lcc_meta::Metadata) {
    let (read, _) = meta_of(packet);
    let name = |s: &str| s.trim().chars().take(MAX_PACKET_NAME).collect::<String>();
    let positive = |v: Option<f32>| v.filter(|v| v.is_finite() && *v > 0.0);
    let (make, model) = (name(&read.camera_make), name(&read.camera_model));
    if !make.is_empty() || !model.is_empty() {
        if !make.is_empty() {
            m.camera_make = make;
        }
        if !model.is_empty() {
            m.camera_model = model;
        }
        m.camera = lcc_catalog::camera_label(&m.camera_make, &m.camera_model);
    }
    let lens = name(&read.lens);
    if !lens.is_empty() {
        m.lens = lens;
    }
    if !read.lens_make.trim().is_empty() {
        m.lens_make = name(&read.lens_make);
    }
    if !read.shutter.is_empty() {
        (m.shutter, m.exposure_time) = (read.shutter, read.exposure_time);
    }
    m.aperture = positive(read.aperture).or(m.aperture);
    m.focal_mm = positive(read.focal_mm).or(m.focal_mm);
    m.iso = read.iso.or(m.iso);
    m.flash = read.flash.or(m.flash);
    m.exposure_bias = read.exposure_bias.or(m.exposure_bias);
}

/// Lens corrections embedded in a raw's `OpcodeList3` (`WarpRectilinear`, `WarpRectilinear2`, `FixVignetteRadial`: a DNG's own, or the
/// raw reader's equivalent of the camera's correction, e.g. Panasonic / Leica RW2 distortion), re-expressed for the
/// default-cropped, EXIF-oriented image. These are the only "profile" corrections the app applies.
///
/// What the lens keeps is not the whole list: without a `WarpRectilinear2` the first `WarpRectilinear` and the first
/// `FixVignetteRadial`, with one up to `WARP_STAGES` warp stages in list order (the rest are not drawn), and the
/// vignette is read at the source position whatever its place in the list. `lcc_raw::opcodes::apply_list3` applies
/// every opcode in list order instead; `tests_lens_parity.rs` pins where the two agree and where they do not.
pub fn embedded_lens(raw: &lcc_raw::RawInfo) -> Option<lcc_develop::EmbeddedLens> {
    use lcc_develop::{EmbeddedLens, EmbeddedVignette, EmbeddedWarp, EmbeddedWarpStage, WARP_STAGES};
    use lcc_geom::Point;
    use lcc_raw::Opcode;
    let (aw, ah) = (raw.active_area.width as f64, raw.active_area.height as f64);
    if aw < 2.0 || ah < 2.0 {
        return None;
    }
    let c = raw.default_crop();
    let (cx0, cy0, cw, ch) = (c.x as f64, c.y as f64, c.width as f64, c.height as f64);
    // opcode centres are relative to the (uncropped) active area; the lens keeps them in the cropped image's pixel-edge units
    let centre = |rel: [f64; 2]| -> (Point, f64) {
        let frame = lcc_raw::opcodes::OpticalFrame::new(raw.active_area.width, raw.active_area.height, rel);
        let (c, radius) = frame.in_edge_units([cx0, cy0], [cw, ch]);
        (Point::new(c[0], c[1]), radius)
    };
    let mut lens = EmbeddedLens::default();
    // opcodes in list order, minus the ones the DNG 1.6 skip rule drops (a WarpRectilinear that follows an optional
    // WarpRectilinear2)
    let ops: Vec<&Opcode> = lcc_raw::opcodes::applied_ops(&raw.opcodes.list3).collect();
    // A DNG with a WarpRectilinear2 keeps every warp opcode as a chain of stages (each warps the one before's output);
    // without one the first WarpRectilinear is the lens warp, as it always was.
    let chain = ops.iter().any(|op| matches!(op, Opcode::WarpRectilinear2 { .. }));
    let mut stages = Vec::new();
    for op in ops {
        match op {
            Opcode::WarpRectilinear2 { planes, center, reciprocal, .. } if !planes.is_empty() => {
                let (center, radius) = centre(*center);
                let p = |i: usize| planes[i.min(planes.len() - 1)];
                stages.push(EmbeddedWarpStage { planes: [p(0), p(1), p(2)], center, radius, reciprocal: *reciprocal });
            }
            Opcode::WarpRectilinear { planes, center, .. } if chain && !planes.is_empty() => {
                // WarpRectilinear is the even-power case of the WarpRectilinear2 set, with no radius limit
                let (center, radius) = centre(*center);
                let p = |i: usize| lcc_raw::opcodes::rectilinear_as_rectilinear2(&planes[i.min(planes.len() - 1)]);
                stages.push(EmbeddedWarpStage { planes: [p(0), p(1), p(2)], center, radius, reciprocal: false });
            }
            Opcode::WarpRectilinear { planes, center, .. } if !chain && !planes.is_empty() && lens.warp.is_none() => {
                let (center, radius) = centre(*center);
                let p = |i: usize| planes[i.min(planes.len() - 1)];
                lens.warp = Some(EmbeddedWarp { planes: [p(0), p(1), p(2)], center, radius });
            }
            Opcode::FixVignetteRadial { k, center, .. } if lens.vignette.is_none() => {
                let (center, radius) = centre(*center);
                lens.vignette = Some(EmbeddedVignette { k: *k, center, radius });
            }
            _ => {}
        }
    }
    // (more stages than a lens keeps: the first ones; real files carry two)
    for (slot, st) in lens.stages.iter_mut().zip(stages.into_iter().take(WARP_STAGES)) {
        *slot = Some(st);
    }
    if lens.warp.is_none() && lens.vignette.is_none() && !lens.has_stages() {
        return None;
    }
    let mut lens = lcc_pipeline::optics::reorient_lens(&lens, raw.orientation, cw, ch);
    // Nikon's in-file correction is one the camera applies to its own JPEGs, as Lightroom does whatever its switch says
    lens.on_by_default = matches!(raw.format, lcc_raw::RawFormat::Nef);
    Some(lens)
}

/// Whether the camera corrects this photo's lens itself (a raw of a checked Nikon Z body): it starts with that
/// correction, and Adobe's "profile corrections off" does not apply to it.
pub(crate) fn camera_corrects_lens(extension: &str, model: &str) -> bool {
    (extension.eq_ignore_ascii_case("nef") || extension.eq_ignore_ascii_case("nefx")) && lcc_raw::nikon_corrects_lens(model)
}

/// [`camera_corrects_lens`] of a catalogued photo. A catalog import's unread original has no camera model yet: its
/// record's default says it.
pub(crate) fn photo_corrects_lens(p: &lcc_catalog::Photo) -> bool {
    p.embedded_lens.as_deref().is_some_and(|l| l.on_by_default) || camera_corrects_lens(p.extension(), &p.meta.camera_model)
}

/// The lens record of such a photo before its file has been read (offline, read later, or a raw that can't be decoded
/// yet): no geometry, on by default. The read replaces it, keeping the default.
pub(crate) fn unread_camera_lens() -> lcc_develop::EmbeddedLens {
    lcc_develop::EmbeddedLens { on_by_default: true, ..Default::default() }
}

/// A camera's correction does not start on for a frame that may not be its whole image area: never checked against
/// the camera's JPEG there. `active` is the full image's active area.
fn off_for_a_smaller_area(mut lens: lcc_develop::EmbeddedLens, bytes: &[u8], active: [usize; 2]) -> lcc_develop::EmbeddedLens {
    lens.on_by_default &= !lcc_raw::read_sensor_window(bytes, active).may_be_a_smaller_area();
    lens
}

/// Probe a video clip on disk (native): the content hash and SHA-1 of the whole file, streamed in
/// 1 MiB chunks (a multi-GB clip is never read into memory; the hash equals [`lcc_preview::hash_bytes`]
/// of its bytes, so duplicate detection and Import → Copy's verification work as for photos), then
/// the container's facts from [`lcc_video::probe`]: display size, duration, frame rate, codec,
/// audio, creation date (normalised like Exif dates, `YYYY-MM-DDThh:mm:ss[±hh:mm]`) and GPS. A clip
/// whose container can't be read still imports (described by its file only, `video: None`).
pub fn probe_video_file(path: &std::path::Path) -> Result<ProbeInfo, String> {
    use std::io::Read;
    let name = path.to_string_lossy().to_string();
    // (counted, so the I/O scheduler sees a long clip progressing)
    // (a plain file only: a pipe or a device named like a clip would wait or never end; a link to a clip is the clip)
    let (file, _) = lcc_readcap::open_read(path, lcc_readcap::Follow::Links).map_err(|e| format!("{name}: {e}"))?;
    let mut f = crate::bounded_read::counting(file);
    let mut hash = lcc_preview::Hasher128::new();
    let mut sha = lcc_hash::Sha1::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("{name}: {e}")),
        };
        let chunk = buf.get(..n).unwrap_or_default();
        hash.update(chunk);
        sha.update(chunk);
        size = size.saturating_add(n as u64);
    }
    let mut info = video_probe_base(&name, size, Some(hash.finish().to_string()), Some(sha.finish().to_hex()));
    match lcc_video::probe(path) {
        Ok(v) => apply_video_info(&mut info, &v),
        Err(e) => log::debug!("{name}: no video facts ({e})"),
    }
    Ok(info)
}

/// What a clip is described by before its container is read: its file only (size and hashes), a 1x1 picture and a
/// source colour that says "looked at, nothing found" (a clip has none to read; unset, the background colour scan
/// would visit it and write the same answer). The one place the two producers of a clip's probe ([`probe_bytes`] and
/// [`probe_video_file`]) start from, so they cannot drift.
fn video_probe_base(name: &str, file_size: u64, content_hash: Option<String>, sha1: Option<String>) -> ProbeInfo {
    ProbeInfo {
        width: 1,
        height: 1,
        format: ext_upper(name),
        kind: MediaKind::Video,
        file_size,
        content_hash,
        sha1,
        meta: Meta { source_colour: Some(lcc_meta::SourceColour::nothing_found()), ..Default::default() },
        ..Default::default()
    }
}

/// Fill a clip's probe from [`lcc_video::probe`]'s facts.
pub(crate) fn apply_video_info(info: &mut ProbeInfo, v: &lcc_video::VideoInfo) {
    // (the rule the stream facts below use: a length is finite and above zero; a clip of no length has none recorded)
    let duration = (v.duration.is_finite() && v.duration > 0.0).then_some(v.duration);
    if v.width > 0 && v.height > 0 {
        (info.width, info.height) = (v.width, v.height);
    }
    info.duration = duration;
    info.captured = v.created.as_deref().and_then(video_date);
    info.meta.gps = v.gps.filter(|(la, lo)| la.is_finite() && lo.is_finite() && la.abs() <= 90.0 && lo.abs() <= 180.0);
    // the stream facts the clip's commands use: the one conversion (and acceptance rule) the first-use
    // probe shares ([`crate::video::VideoInfo::from_probe`]). A clip it refuses (undecodable, no duration
    // or frame rate) imports described by its file only (`video: None`), and playing it says why; it is
    // never catalogued with a zero duration, which would refuse every trim and poster time (and `info.duration`
    // above is left unset for one)
    match crate::video::VideoInfo::from_probe(v) {
        Ok(facts) => info.video = Some(facts.to_meta()),
        Err(why) => log::debug!("a clip not catalogued as playable ({why})"),
    }
}

/// A clip's creation date (QuickTime `creationdate` / `©day`, ISO 8601) in the catalog's capture
/// date form ([`lcc_meta::DateTime::to_iso`], as photos' Exif dates). `None` when it isn't a date.
pub(crate) fn video_date(s: &str) -> Option<String> {
    let d = lcc_meta::DateTime::parse_iso(s)?;
    // a date before 1901 (a zero or epoch-default date) is no capture time. A file whose only date is a
    // year (lcc-video's last resort) keeps it as the year it is (`2026`, [`lcc_meta::DatePrecision::Year`]):
    // `to_iso` writes the precision stated, never an invented day
    (d.year > 1900).then(|| d.to_iso())
}

/// A probed as-shot white balance (temperature, tint) as the catalog may keep it: a pair with a number that is not
/// finite (a crafted white point in a DNG gives an infinite or NaN tint) is none, since the catalog refuses the whole
/// operation holding one and an import is one operation for every photo in it.
fn finite_wb(wb: (f64, f64)) -> Option<(f64, f64)> {
    (wb.0.is_finite() && wb.1.is_finite()).then_some(wb)
}

fn ext_upper(name: &str) -> String {
    std::path::Path::new(name).extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default()
}

/// The lens correction for a raw file's bytes with the lens the user `picked` ([`crate::lens_profiles::resolve_picked`])
/// → (the correction, whether it is the file's own). Not a raw: an error.
pub fn lens_for_bytes(bytes: &[u8], picked: Option<&crate::lens_profiles::GivenLens>) -> Result<(Option<lcc_develop::EmbeddedLens>, bool), String> {
    if lcc_raw::probe(bytes).is_none() {
        return Err("not a raw file".into());
    }
    let raw = crate::raw_decoder::probe_info(bytes).map_err(|e| e.to_string())?;
    let mut m = lcc_meta::extract(bytes);
    m.fill_missing(&raw.metadata);
    let window = lcc_raw::sensor_window(bytes, [raw.active_area.width, raw.active_area.height]);
    let resolved = crate::lens_profiles::resolve_picked(&raw, window, || m.clone(), picked);
    let from_file = matches!(resolved, Some((_, crate::lens_profiles::Applied::Embedded)));
    Ok((resolved.map(|(l, _)| l), from_file))
}

/// Probe a file's bytes: kind, dimensions (oriented), metadata. No pixel data is decompressed:
/// raws are described from their headers ([`lcc_raw::probe_info`]), other images too
/// ([`lcc_codecs::read_header`], which refuses truncated files but can't see damage inside
/// compressed data that is all there: such a file imports and shows as unreadable when rendered).
pub fn probe_bytes(name: &str, bytes: &[u8]) -> Result<ProbeInfo, String> {
    probe_bytes_hashed(name, bytes, true)
}

/// [`probe_bytes`], with the content hash and SHA-1 only when `hashed`: a browse's header probe
/// ([`fs_browse_probe`]) hashes nothing, since its bytes may be a sparse read of the file.
pub fn probe_bytes_hashed(name: &str, bytes: &[u8], hashed: bool) -> Result<ProbeInfo, String> {
    let content_hash = hashed.then(|| lcc_preview::hash_bytes(bytes).to_string());
    let sha1 = hashed.then(|| lcc_hash::sha1_bytes(bytes).to_hex());
    if crate::import::is_video_name(name) {
        // A video clip: catalogued as MediaKind::Video. Its stream facts (size, duration, codec) come from
        // the video backend's probe, which fills `Photo::video`; until then it is described by its file only.
        return Ok(video_probe_base(name, bytes.len() as u64, content_hash, sha1));
    }
    let mut m = lcc_meta::extract(bytes);
    let (mut meta, captured) = meta_of(&m);
    let (rating, flag) = match m.rating {
        Some(r) if r < 0 => (0, lcc_catalog::Flag::Reject),
        Some(r) => (r.clamp(0, 5) as u8, lcc_catalog::Flag::None),
        None => (0, lcc_catalog::Flag::None),
    };
    let label = m.label.as_deref().and_then(|l| lcc_catalog::ColorLabel::parse(l.trim()));
    let label_text = m.label.clone();
    if lcc_raw::probe(bytes).is_some() {
        let mut raw = match crate::raw_decoder::probe_info(bytes).map_err(|e| preview_reason(bytes, e)) {
            Ok(r) => r,
            Err(Ok(why)) => {
                // a raw variant we can't decode yet: describe it from its embedded preview
                let (w, h) = embedded_preview_size(bytes).ok_or(format!("unsupported raw ({why}) without an embedded preview"))?;
                meta.source_colour = Some(crate::source_colour::of_bytes(bytes));
                return Ok(ProbeInfo {
                    width: w,
                    height: h,
                    format: ext_upper(name),
                    kind: MediaKind::Raw,
                    file_size: bytes.len() as u64,
                    captured,
                    meta,
                    rating,
                    flag,
                    label,
                    label_text,
                    as_shot_wb: None,
                    content_hash,
                    xmp: lcc_meta::embedded(bytes).xmp,
                    orientation: m.orientation,
                    preview_only: Some(why),
                    sha1,
                    ..Default::default()
                });
            }
            Err(Err(e)) => return Err(e),
        };
        let (w, h) = raw.developed_size();
        let (mut w, mut h) = (w.max(1) as u32, h.max(1) as u32);
        if raw.orientation.swaps_axes() {
            std::mem::swap(&mut w, &mut h);
        }
        crate::camera_profiles::apply_dcp(&mut raw.color, &raw.metadata);
        m.fill_missing(&raw.metadata);
        if meta.lens.is_empty()
            && let Some(lens) = m.lens_name()
        {
            meta.lens = lens;
            meta.maker_lens = maker_lens_of(&m);
        }
        // (the depth the header probe just read; the raw format is a colour filter array, whatever its container)
        meta.source_colour = Some(lcc_meta::SourceColour {
            bits: u8::try_from(raw.bits).unwrap_or(0),
            model: lcc_meta::ColourModel::Raw,
            profile: String::new(),
            version: lcc_meta::READER_VERSION,
        });
        let scale = WbScaleOf::new(raw.format, &raw.color, raw.wb_multipliers, &raw.metadata);
        let as_shot_wb = finite_wb(scale.as_shot(lcc_raw::color::as_shot_white_xy_of(&raw)));
        let window = lcc_raw::sensor_window(bytes, [raw.active_area.width, raw.active_area.height]);
        let resolved = crate::lens_profiles::resolve_raw(&raw, window, || m.clone(), None);
        let lens_from_file = matches!(resolved, Some((_, crate::lens_profiles::Applied::Embedded)));
        return Ok(ProbeInfo {
            embedded_lens: resolved.map(|(l, _)| off_for_a_smaller_area(l, bytes, [raw.active_area.width, raw.active_area.height])),
            lens_from_file,
            width: w,
            height: h,
            format: ext_upper(name),
            kind: MediaKind::Raw,
            file_size: bytes.len() as u64,
            captured,
            file_modified: None,
            captured_is_file_date: false,
            meta,
            rating,
            flag,
            label,
            label_text,
            as_shot_wb,
            content_hash,
            xmp: lcc_meta::embedded(bytes).xmp,
            orientation: Some(raw.orientation),
            preview_only: None,
            sha1,
            video: None,
            duration: None,
        });
    }
    let fmt = lcc_codecs::sniff(bytes).ok_or("unrecognized file format")?;
    if let Some(why) = fmt.not_decodable() {
        // e.g. "Heif files can't be opened: HEIC/HEIF support isn't included in this build of the app"
        return Err(format!("{fmt:?} files can't be opened: {why}"));
    }
    // headers only (issue #367: decoding the pixels was nearly all of an import's CPU time)
    let header = lcc_codecs::read_header(bytes).map_err(|e| e.to_string())?;
    let o = Orientation::from_exif(header.orientation);
    let (mut w, mut h) = (header.width, header.height);
    if o.swaps_axes() {
        std::mem::swap(&mut w, &mut h);
    }
    // regions another app drew on the photo as stored: `extract` could only tell by the size the metadata states, which
    // can be missing or wrong; the header's is the size as stored, so the boxes as written are turned by it (#2674)
    // and boxes drawn before the pixels themselves were turned (no orientation, opposite shape) are turned to match
    // them (upstream #4378)
    if !meta.regions.is_empty()
        && let Some(xmp) = lcc_meta::embedded(bytes).xmp.and_then(|x| lcc_meta::parse_xmp(&x).ok())
        && let Some(drawn_on) = xmp.regions_drawn_on()
        && !xmp.metadata.regions.is_empty()
    {
        let stored = (header.width, header.height);
        let mut regions = xmp.metadata.regions.clone();
        // (always replaced: `extract` may have turned them by an Exif size the pixels don't have)
        if o.swaps_axes() {
            lcc_meta::upright_regions(&mut regions, drawn_on, o, stored);
        } else {
            lcc_meta::regions_onto_turned_pixels(&mut regions, drawn_on, stored, xmp.regions_turn());
        }
        meta.regions = regions;
    }
    let format = match ext_upper(name).as_str() {
        "JPG" | "JPEG" => "JPEG".to_string(),
        "" => format!("{fmt:?}").to_uppercase(),
        e => e.to_string(),
    };
    meta.source_colour = Some(crate::source_colour::of_bytes(bytes));
    Ok(ProbeInfo {
        width: w,
        height: h,
        format,
        kind: MediaKind::Image,
        file_size: bytes.len() as u64,
        captured,
        file_modified: None,
        captured_is_file_date: false,
        meta,
        rating,
        flag,
        label,
        label_text,
        as_shot_wb: None,
        content_hash,
        embedded_lens: None,
        lens_from_file: false,
        xmp: crate::sidecar::jpeg_header_xmp(bytes),
        orientation: m.orientation,
        preview_only: None,
        sha1,
        video: None,
        duration: None,
    })
}

/// Why a raw that failed to decode should show its embedded preview instead (`Ok`), or the error
/// to report (`Err`). Variants we can't decode yet always fall back. So does any CR3 error: the CRX
/// decoder is verified on few bodies, and every CR3 opened from its embedded JPEG before it existed.
/// So does any other failure of a recognised raw (damaged or oversized raw data, unreadable TIFF
/// structure): its preview may still be intact. Only a file that is not a raw reports an error.
pub(crate) fn preview_reason(bytes: &[u8], e: lcc_raw::RawError) -> Result<String, String> {
    use lcc_raw::RawError;
    match e {
        RawError::Unsupported(why) => Ok(why),
        e if lcc_raw::probe(bytes) == Some(lcc_raw::RawFormat::Cr3) => Ok(format!("CR3 {e}")),
        RawError::NotRaw => Err(RawError::NotRaw.to_string()),
        e => Ok(e.to_string()),
    }
}

/// The longest output edge that is demosaiced bilinearly: a thumbnail-sized picture does not show AHD's extra detail and
/// is cheaper without it. Longer ones (larger exports, 1:1) get AHD. It applies to exports too: a small export of a
/// raw that is not binned (X-Trans, say) is bilinear while a larger one is AHD.
const THUMB_DEMOSAIC_MAX_EDGE: usize = 600;

/// The method that develops a mosaic whose picture is `max_edge` long: the one choice the demosaic and the sensor-noise
/// model's [`lcc_pipeline::sensor_noise::Develop::Demosaic`] must agree on. `ahd_blend` is process V17's
/// ([`LoadOptions::ahd_blend`]): above the thumbnail edge it takes the AHD blend (no maze in noisy flat areas) in place of AHD.
fn demosaic_method_for(max_edge: usize, ahd_blend: bool) -> lcc_raw::Method {
    if max_edge <= THUMB_DEMOSAIC_MAX_EDGE {
        lcc_raw::Method::Bilinear
    } else if ahd_blend {
        lcc_raw::Method::AhdBlend
    } else {
        lcc_raw::Method::Ahd
    }
}

/// Sensor clip level (normalised) for highlight reconstruction: [`lcc_raw::SENSOR_CLIP_LEVEL`], the one level the
/// preview, the export, the denoiser and the merge frames all call clipped.
pub(crate) const HIGHLIGHT_CLIP: f32 = lcc_raw::SENSOR_CLIP_LEVEL;

/// How many stops above the sensor's clip a decode with [`LoadOptions::highlight_headroom`] rebuilds fully clipped
/// highlights ([`lcc_raw::highlight::reconstruct_brighter`]).
pub(crate) const HIGHLIGHT_HEADROOM: f32 = 0.0;

/// The headroom (stops) a decode with `options` rebuilds clipped highlights with.
/// A raw file decoded as process number `process` reads it: V1 to V14 keep the levels they read a Sony 12-bit
/// uncompressed file with ([`lcc_raw::decode_v8_levels`]), V17 takes upstream #3429's.
pub(crate) fn decode_raw_at(bytes: &[u8], process: u32) -> lcc_raw::Result<lcc_raw::RawImage> {
    crate::raw_decoder::decode_at(bytes, process)
}

pub(crate) fn headroom_of(options: &LoadOptions) -> f32 {
    if options.highlight_headroom { HIGHLIGHT_HEADROOM } else { 0.0 }
}

/// How a decode with `options` rebuilds clipped highlights: process V17's ([`LoadOptions::highlight_headroom`])
/// with its headroom and partly clipped areas in their rim's hue ([`lcc_raw::highlight::Rebuild::rim_hue`]), as
/// Lightroom Classic does; V1–V9 as before.
pub(crate) fn rebuild_of(options: &LoadOptions) -> lcc_raw::highlight::Rebuild {
    lcc_raw::highlight::Rebuild { headroom: headroom_of(options), rim_hue: options.highlight_headroom }
}

/// How a raw's camera RGB becomes the linear Rec.2020 the pipeline takes.
pub(crate) struct CameraColourModel<'a> {
    /// White-balance multipliers (as shot).
    pub wb: [f32; 3],
    /// White-balanced camera RGB → linear Rec.2020: the camera matrix, or a look fitted to the camera's JPEG on top.
    pub matrix: lcc_color::Mat3,
    pub gain: f32,
    /// A DNG profile's hue/saturation map and look table.
    pub tables: Option<&'a lcc_raw::profile::ProfileTables>,
    /// A fitted camera look's hue/saturation table.
    pub hue_sat: Option<&'a crate::camera_preview::HueSat<'a>>,
}

impl CameraColourModel<'_> {
    /// Rebuild sensor-clipped channels; fully clipped highlights become [`clipped_white`] of the matrix, so they
    /// come out of [`Self::apply`] neutral, rebuilt as `how` says ([`rebuild_of`]).
    pub fn rebuild_highlights(&self, img: &mut Rgb32f, how: lcc_raw::highlight::Rebuild) {
        lcc_raw::highlight::reconstruct_how(img, self.wb, HIGHLIGHT_CLIP, clipped_white(&self.matrix), how, None);
    }

    /// [`Self::rebuild_highlights`] with the photo's method; `mask` tells the clipped channels of a binned image
    /// ([`lcc_raw::RawImage::develop_binned_masked`]).
    pub fn rebuild_highlights_with(&self, img: &mut Rgb32f, mode: lcc_raw::highlight::Mode, mask: Option<&[u8]>) {
        lcc_raw::highlight::reconstruct_mode(img, self.wb, HIGHLIGHT_CLIP, clipped_white(&self.matrix), mode, mask);
    }

    /// [`Self::rebuild_highlights`] for a binned image, whose clipped channels `mask` tells.
    pub fn rebuild_highlights_masked(&self, img: &mut Rgb32f, mask: &[u8], how: lcc_raw::highlight::Rebuild) {
        lcc_raw::highlight::reconstruct_how(img, self.wb, HIGHLIGHT_CLIP, clipped_white(&self.matrix), how, Some(mask));
    }

    /// [`Self::rebuild_highlights`] (or [`Self::rebuild_highlights_masked`] with a `mask`) followed by process V17's
    /// colour near the clip ([`NearClip`]), whose rims the rebuild reads in their moved colour: a clipped area meets its
    /// unclipped surroundings in the colour they end up with. A pixel with only red clipped keeps its rebuilt red while
    /// green and blue move as an unclipped neighbour's do, so the band where only red clips joins the wall around it
    /// (left alone it stayed 10–14 degrees redder at −3 EV: a hard orange line). Under magenta light a pixel with only
    /// blue clipped takes the magenta move ([`NearClip::magenta`]) as an unclipped neighbour does at the clip, both as far
    /// as blue is clipped over an area around them ([`lcc_raw::highlight::BlueExtent`], the rebuild's own measure). Every
    /// other clipped pixel keeps what the rebuild gave it: moving the blue of warm pixels with only green clipped turned
    /// them 10 degrees too red.
    pub fn rebuild_highlights_near_clip(&self, img: &mut Rgb32f, mask: Option<&[u8]>, how: lcc_raw::highlight::Rebuild, nc: &NearClip) {
        use lcc_raw::highlight::{BlueExtent, CLIPPED_B, CLIPPED_R};
        use rayon::prelude::*;
        let clipped = Self::clipped_channels(img, mask);
        let area = BlueExtent::new(img.width, img.height, |i| clipped.get(i).is_some_and(|b| b & CLIPPED_B != 0));
        let colour = |p: [f32; 3]| nc.pixel(p, [false; 3]);
        let white = clipped_white(&self.matrix);
        lcc_raw::highlight::reconstruct_how_rim(img, self.wb, HIGHLIGHT_CLIP, white, how, mask, Some(&colour));
        let w = img.width.max(1);
        img.data.par_iter_mut().zip(clipped.par_iter()).enumerate().for_each(|(i, (p, &bits))| {
            let area = || area.as_ref().map_or(0.0, |a| a.weight(i % w, i / w));
            match bits {
                0 => {
                    let q = nc.pixel(*p, [false; 3]);
                    *p = if q[2] >= NEAR_CLIP_MAGENTA_ONSET { nc.magenta(q, white, area()) } else { q };
                }
                CLIPPED_R => *p = nc.pixel(*p, [true, false, false]),
                CLIPPED_B => *p = nc.magenta(*p, white, area()),
                _ => {}
            }
        });
    }

    /// Per pixel, its clipped channels ([`lcc_raw::highlight::CLIPPED_R`] etc.): by value, and as a binned image's
    /// `mask` says (ignored unless one entry per pixel).
    pub fn clipped_channels(img: &Rgb32f, mask: Option<&[u8]>) -> Vec<u8> {
        use lcc_raw::highlight::{CLIPPED_B, CLIPPED_G, CLIPPED_R};
        let mask = mask.filter(|m| m.len() == img.data.len());
        img.data
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let m = mask.and_then(|m| m.get(i)).copied().unwrap_or(0) & (CLIPPED_R | CLIPPED_G | CLIPPED_B);
                let v = |c: usize, bit: u8| if p[c] >= HIGHLIGHT_CLIP { bit } else { 0 };
                m | v(0, CLIPPED_R) | v(1, CLIPPED_G) | v(2, CLIPPED_B)
            })
            .collect()
    }

    /// White balance, matrix, tables and baseline exposure, in place.
    pub fn apply(&self, img: &mut Rgb32f) {
        let (wb, m, gain) = (self.wb, self.matrix.to_f32(), self.gain);
        if let (None, Some(hue_sat)) = (self.tables, self.hue_sat) {
            // a fitted camera look: `pixel`, `LANES` pixels at a time so the table step vectorises (same bits)
            const LANES: usize = 16;
            lcc_raster::par_rows(&mut img.data, img.width, |_, row| {
                for chunk in row.chunks_mut(LANES) {
                    let mut rgb = [[0.0f32; LANES]; 3];
                    for (l, p) in chunk.iter().enumerate() {
                        let c = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
                        for (i, rgb) in rgb.iter_mut().enumerate() {
                            rgb[l] = (m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2]) * gain;
                        }
                    }
                    let out = hue_sat.apply_lanes(rgb);
                    for (l, p) in chunk.iter_mut().enumerate() {
                        *p = finite([out[0][l], out[1][l], out[2][l]]);
                    }
                }
            });
            return;
        }
        img.map_in_place(|p| self.pixel(&m, p));
    }

    /// [`Self::apply`] to one pixel; `m` is the matrix as `f32`.
    fn pixel(&self, m: &[[f32; 3]; 3], p: [f32; 3]) -> [f32; 3] {
        let (wb, gain) = (self.wb, self.gain);
        let c = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
        let rgb = [
            m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
            m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
            m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
        ];
        let rgb = match self.tables {
            Some(tables) => tables.apply(rgb, gain),
            None => rgb.map(|v| v * gain),
        };
        finite(self.hue_sat.map_or(rgb, |h| h.apply(rgb)))
    }
}

/// [`NearClip`]: the share of the way to the brightest channel a channel moves at the clip (0.6–0.7 fit about as
/// well; at 0.6 frame 3228 at Highlights −100 came out 0.5 dE further from Lightroom in L* 60–75, its pull reading the
/// brighter glow)…
const NEAR_CLIP_AMOUNT: f32 = 0.5;
/// …the raw level (share of the white level) where the move starts…
const NEAR_CLIP_ONSET: f32 = 0.338;
/// …and the shape of its ramp between them.
const NEAR_CLIP_POWER: f32 = 1.175;
/// [`NearClip`] is for warm and red light: it phases out over this many stops of blue over green around
/// [`NEAR_CLIP_MAGENTA_AT`], so saturated magenta light keeps its colour near the clip as Lightroom Classic does…
const NEAR_CLIP_WARM: f32 = 0.4;
/// …this many stops of blue over green (white-balanced). On round24's magenta chart at +3.35 EV the patches with red
/// clipped and blue 1.7 and 2.0 stops over green, C* 156 and 160 in Lightroom, came out at 61 and 65 with the move; the
/// red one with blue 0.6 stops over green is pale in Lightroom (C* 16), and the move gives that (dE00 0.4, 3.5 without).
/// Phased out from blue equal to green, the move left that red patch too pink…
const NEAR_CLIP_MAGENTA_AT: f32 = 1.3;
/// …but only as far as the colour is saturated (1 − smallest / largest white-balanced channel, from `.0` to `.1`):
/// near-white purple highlights keep the move, which brought them nearer Lightroom (frame 6698 at −3 EV: without it,
/// band L* 75–85 7.07 → 7.48 dE).
const NEAR_CLIP_MAGENTA_SAT: (f32, f32) = (0.3, 0.6);
/// [`NearClip::magenta`]: the share of the way to the clipped neutral (at its own level) a pixel under magenta light
/// moves once its blue reaches the clip. On round24's magenta chart at +3.35 EV Lightroom Classic renders the patches
/// with only blue clipped pale (L* 77–93, C* 24–57) where green lies within 1.05 stops of its clip, deep violet further
/// under; with their own colour kept (`lcc_raw::highlight`) this share gives both through the finish (dE00 2.5–5.0 on
/// the four pale ones, frame 4941's at +1.33 EV among them, and 1.1 on the nearest violet; 0.1 left the pale ones
/// violet, 0.2 turned the violets pale). Without it the clip at ProPhoto's edge left the pale ones deep violet (dE00
/// 34–36)…
const NEAR_CLIP_MAGENTA_FADE: f32 = 0.15;
/// …phased in from this raw level of blue (share of the white level) to the clip, so that nothing steps where blue
/// clips (violet patches with blue at 0.91–0.95 of the clip keep Lightroom's chroma), and out again as red rises from
/// it to its own clip: magenta with red clipped keeps its full chroma in Lightroom (C* 160)…
const NEAR_CLIP_MAGENTA_ONSET: f32 = 0.9;
/// …as far as green lies this many stops under the lower of red and blue (white-balanced): magenta light.
const NEAR_CLIP_MAGENTA_SIDE: f32 = 0.3;

/// Lightroom Classic's colour near the sensor's clip (process V17), on warm light (red the brightest white-balanced
/// channel): as a raw channel nears the clip, LrC moves the colour toward its brightest channel, by the raw level and
/// the same at every Exposure. Each linear ProPhoto channel (the space of V17's tone) other than the brightest moves
/// toward it by [`NEAR_CLIP_AMOUNT`] × ((raw − [`NEAR_CLIP_ONSET`]) / (1 − [`NEAR_CLIP_ONSET`]))^[`NEAR_CLIP_POWER`],
/// `raw` the lower of the matching camera channel's level and red's (1 = the file's white level), so nothing under the
/// onset changes. Fitted on Lightroom Classic exports of 68 R5 C frames, each raw at two to four Exposures from +1 to
/// −3, at the white balance the exports record: a warm wall whose green lies 0.2 stops under the clip turns about 10
/// degrees yellower. The same move on
/// white-balanced camera RGB lowered blue through the camera matrix and gave bright warm colours 4–10 C* more than LrC
/// at Exposure 0 and +1 (frame 3228's band L* 85–92 went from 4.4 to 5.0 dE); skies and foliage near the clip came
/// out worse with it, so they are left alone.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NearClip {
    wb: [f32; 3],
    /// White-balanced camera RGB → linear ProPhoto, and back.
    to_pp: [[f32; 3]; 3],
    from_pp: [[f32; 3]; 3],
}

impl NearClip {
    /// For a colour model's white balance and matrix (white-balanced camera RGB → linear Rec.2020); `None` when the
    /// white balance isn't positive or the matrix can't be inverted.
    pub fn new(wb: [f32; 3], matrix: &lcc_color::Mat3) -> Option<NearClip> {
        if !wb.iter().all(|v| v.is_finite() && *v > 0.0) {
            return None;
        }
        let rec2020_to_pp =
            lcc_color::PROPHOTO.from_xyz().mul(&lcc_color::bradford(lcc_color::D65, lcc_color::D50)).mul(&lcc_color::REC2020.to_xyz());
        let to = rec2020_to_pp.mul(matrix);
        let (to_pp, from_pp) = (to.to_f32(), to.inverse()?.to_f32());
        let finite = to_pp.iter().chain(from_pp.iter()).flatten().all(|v| v.is_finite());
        finite.then_some(NearClip { wb, to_pp, from_pp })
    }

    /// One pixel of camera RGB (1 = the white level); the channels `keep` marks (clipped before the rebuild) keep their
    /// value. A pixel that isn't warm light, lies under the onset or isn't a valid colour comes back bit for bit.
    pub fn pixel(&self, p: [f32; 3], keep: [bool; 3]) -> [f32; 3] {
        let (amount, onset, power) = (NEAR_CLIP_AMOUNT, NEAR_CLIP_ONSET, NEAR_CLIP_POWER);
        let wb = self.wb;
        if !p.iter().all(|v| v.is_finite() && *v >= 0.0) {
            return p;
        }
        let c = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
        if c[0] < c[1] || c[0] < c[2] {
            return p;
        }
        // warm or red, not saturated magenta: blue under [`NEAR_CLIP_MAGENTA_AT`] stops over green, phased over
        // [`NEAR_CLIP_WARM`] stops, as far as the colour is saturated ([`NEAR_CLIP_MAGENTA_SAT`])
        let smooth = |x: f32| {
            let x = x.clamp(0.0, 1.0);
            x * x * (3.0 - 2.0 * x)
        };
        let hue = smooth(((c[1].max(1e-9) / c[2].max(1e-9)).log2() + NEAR_CLIP_MAGENTA_AT) / NEAR_CLIP_WARM + 0.5);
        let (lo, sat_at) = (c[1].min(c[2]), NEAR_CLIP_MAGENTA_SAT);
        let sat = smooth((1.0 - lo / c[0].max(1e-9) - sat_at.0) / (sat_at.1 - sat_at.0));
        let warm = 1.0 - (1.0 - hue) * sat;
        if warm <= 0.0 {
            return p;
        }
        let w: [f32; 3] = std::array::from_fn(|i| {
            let t = ((p[i].min(p[0]) - onset) / (1.0 - onset)).clamp(0.0, 1.0);
            if i == 0 || keep[i] || t <= 0.0 { 0.0 } else { warm * amount * t.powf(power) }
        });
        if w[1] <= 0.0 && w[2] <= 0.0 {
            return p;
        }
        let mul = |m: &[[f32; 3]; 3], v: [f32; 3]| -> [f32; 3] { std::array::from_fn(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2]) };
        let q = mul(&self.to_pp, c);
        let top = q[0].max(q[1]).max(q[2]);
        let moved = mul(&self.from_pp, std::array::from_fn(|i| q[i] + w[i] * (top - q[i])));
        let out: [f32; 3] = std::array::from_fn(|i| if keep[i] { p[i] } else { moved[i] / wb[i] });
        if out.iter().all(|v| v.is_finite()) { out } else { p }
    }

    /// One pixel of camera RGB (1 = the white level), after the rebuild, under magenta light as its blue nears or passes
    /// the clip ([`NEAR_CLIP_MAGENTA_FADE`]): it moves toward the clipped neutral `white` (white-balanced camera RGB) at
    /// its own level, as far as `area` says blue is clipped over an area around it, not on a thin feature
    /// ([`lcc_raw::highlight::BlueExtent::weight`]; Lightroom Classic keeps a thin line of clipped blue in its light's
    /// colour). For unclipped pixels and those with only blue clipped. A pixel whose blue lies under the onset, whose red
    /// reached its clip, away from clipped areas, that isn't magenta light or isn't a valid colour comes back bit for bit.
    pub fn magenta(&self, p: [f32; 3], white: [f32; 3], area: f32) -> [f32; 3] {
        let (fade, onset) = (NEAR_CLIP_MAGENTA_FADE, NEAR_CLIP_MAGENTA_ONSET);
        if !p.iter().chain(white.iter()).all(|v| v.is_finite() && *v >= 0.0) || !area.is_finite() {
            return p;
        }
        let smooth = |x: f32| {
            let x = x.clamp(0.0, 1.0);
            x * x * (3.0 - 2.0 * x)
        };
        let near = |v: f32| smooth((v - onset) / (1.0 - onset));
        let t = fade * near(p[2]) * (1.0 - near(p[0])) * area.clamp(0.0, 1.0);
        if t <= 0.0 {
            return p;
        }
        let wb = self.wb;
        let c = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
        let t = t * smooth((c[0].min(c[2]).max(1e-9) / c[1].max(1e-9)).log2() / NEAR_CLIP_MAGENTA_SIDE);
        let total = white[0] + white[1] + white[2];
        if t <= 0.0 || total <= 0.0 {
            return p;
        }
        let level = (c[0] + c[1] + c[2]) / total;
        let out: [f32; 3] = std::array::from_fn(|i| (c[i] + (white[i] * level - c[i]) * t) / wb[i]);
        if out.iter().all(|v| v.is_finite()) { out } else { p }
    }
}

#[cfg(test)]
mod near_clip_tests {
    use super::*;
    use lcc_raw::highlight::{CLIPPED_G, CLIPPED_R};

    /// The R5 C brackets' as-shot multipliers (red 2020, green 1024, blue 1811).
    const WB: [f32; 3] = [2020.0 / 1024.0, 1.0, 1811.0 / 1024.0];

    fn model() -> CameraColourModel<'static> {
        CameraColourModel { wb: WB, matrix: lcc_color::Mat3::IDENTITY, gain: 1.0, tables: None, hue_sat: None }
    }

    fn near() -> NearClip {
        NearClip::new(WB, &lcc_color::Mat3::IDENTITY).expect("an invertible model")
    }

    /// Where white-balanced green lies between blue (0) and red (1): higher = yellower for a warm colour.
    fn yellowness(p: [f32; 3]) -> f32 {
        let c = [p[0] * WB[0], p[1] * WB[1], p[2] * WB[2]];
        (c[1] - c[2]) / (c[0] - c[2])
    }

    fn same_bits(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(&b).all(|(x, y)| x.to_bits() == y.to_bits())
    }

    /// A warm wall 0.15 stops under the clip turns yellower and brighter, never past its brightest channel; the same
    /// colour two stops darker is left alone.
    #[test]
    fn a_warm_wall_near_the_clip_turns_yellower_and_far_from_it_stays() {
        let wall = [0.95, 0.86, 0.18];
        let out = near().pixel(wall, [false; 3]);
        assert!(yellowness(out) > yellowness(wall) + 0.03, "{wall:?} -> {out:?}");
        assert!(yellowness(out) < 1.0, "never past the brightest channel: {out:?}");
        assert!(out[1] > wall[1], "green comes up: {out:?}");
        let far = wall.map(|v| v / 4.0);
        assert!(same_bits(near().pixel(far, [false; 3]), far));
    }

    /// Every pixel whose raw channels all lie under the onset, every pixel that isn't warm light (a pale sky, foliage,
    /// magenta light) and every broken one comes back bit for bit: the move only ever touches warm light near the clip.
    #[test]
    fn under_the_onset_off_warm_light_and_broken_pixels_are_bit_identical() {
        let nc = near();
        let mut seed = 0x2545_f491_u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 10_000) as f32 / 10_000.0
        };
        for _ in 0..10_000 {
            let p = [next() * 0.337, next() * 0.337, next() * 0.337];
            assert!(same_bits(nc.pixel(p, [false; 3]), p), "{p:?}");
        }
        // a pale sky, foliage, a blue light, magenta light near the clip (red brightest, blue 2.3 stops over green),
        // broken values
        for p in [
            [0.4, 0.97, 0.6],
            [0.3, 0.6, 0.9],
            [0.3, 0.9, 0.4],
            [0.95, 0.35, 0.97],
            [f32::INFINITY, 0.9, 0.2],
            [0.9, -0.1, 0.2],
            [f32::NAN, 0.9, 0.2],
        ] {
            assert!(same_bits(nc.pixel(p, [false; 3]), p), "{p:?}");
        }
    }

    /// A white balance that isn't positive, or a matrix that can't be inverted, gets no move instead of a broken one.
    #[test]
    fn a_broken_colour_model_gets_no_move() {
        let id = lcc_color::Mat3::IDENTITY;
        assert!(NearClip::new([0.0, 1.0, 1.0], &id).is_none());
        assert!(NearClip::new([f32::NAN, 1.0, 1.0], &id).is_none());
        assert!(NearClip::new(WB, &lcc_color::Mat3([[1.0, 1.0, 0.0], [1.0, 1.0, 0.0], [0.0, 0.0, 1.0]])).is_none());
    }

    /// After the rebuild a pixel with only red clipped moves green and blue as an unclipped neighbour does (left alone,
    /// the band where only red clipped stayed 10–14 degrees redder than the wall around it at −3 EV: a hard orange line)
    /// and keeps its rebuilt red. Every other clipped pixel keeps the rebuild's colour: two clipped channels (their rim's,
    /// already moved), and warm light with only green clipped, whose blue moved toward red turned 10 degrees too red.
    #[test]
    fn only_red_clipped_moves_its_other_channels_and_other_clipped_pixels_keep_the_rebuild() {
        let nc = near();
        let band = [1.05, 0.9, 0.2];
        let moved = nc.pixel(band, [true, false, false]);
        assert_eq!(moved[0], band[0], "the rebuilt red stays");
        assert!(moved[1] > band[1], "green moves as the wall's does: {moved:?}");
        // the wall just outside, red 0.98 and unclipped, moves its green about as far
        let wall = nc.pixel([0.98, 0.9, 0.2], [false; 3]);
        assert!(wall[1] > 0.9 && moved[1] - band[1] > 0.5 * (wall[1] - 0.9), "{moved:?} {wall:?}");
        // through the whole step: red and green clipped (x 32-47), only green clipped (x 48-63), a wall (x < 32)
        let raw = Rgb32f::from_fn(64, 64, |x, _| match x {
            0..32 => [0.9, 0.82, 0.2],
            32..48 => [1.0, 1.0, 0.25],
            _ => [0.8, 1.0, 0.5],
        });
        let how = lcc_raw::highlight::Rebuild { headroom: 0.0, rim_hue: true };
        let mut ours = raw.clone();
        model().rebuild_highlights_near_clip(&mut ours, None, how, &nc);
        let mut rebuilt = raw.clone();
        let colour = |p: [f32; 3]| nc.pixel(p, [false; 3]);
        lcc_raw::highlight::reconstruct_how_rim(
            &mut rebuilt,
            WB,
            HIGHLIGHT_CLIP,
            clipped_white(&lcc_color::Mat3::IDENTITY),
            how,
            None,
            Some(&colour),
        );
        assert_eq!(ours.get(40, 32), rebuilt.get(40, 32), "red and green clipped: the rebuild's");
        assert_eq!(ours.get(56, 32), rebuilt.get(56, 32), "only green clipped: the rebuild's");
        assert!(ours.get(8, 32)[1] > raw.get(8, 32)[1], "the unclipped wall moves");
    }

    /// The share of the way to the clipped neutral `before` moved to reach `after` (white-balanced, at its own level).
    fn faded(before: [f32; 3], after: [f32; 3], white: [f32; 3]) -> f32 {
        let (a, b) = ([0, 1, 2].map(|i| before[i] * WB[i]), [0, 1, 2].map(|i| after[i] * WB[i]));
        let level = a.iter().sum::<f32>() / white.iter().sum::<f32>();
        (b[1] - a[1]) / (white[1] * level - a[1])
    }

    /// Under magenta light (green the lowest white-balanced channel) a pixel whose blue reached the clip in a clipped area
    /// moves [`NEAR_CLIP_MAGENTA_FADE`] of the way to the clipped neutral at its own level, every channel alike, and that
    /// share times `area` elsewhere; nothing steps where blue clips, as the move phases in under it; the same light two
    /// stops darker, a pixel whose red reached its own clip, one that isn't magenta light (a blue light) and one away
    /// from any clipped area are left alone.
    #[test]
    fn under_magenta_light_blue_at_its_clip_moves_toward_the_neutral() {
        let (nc, white) = (near(), clipped_white(&lcc_color::Mat3::IDENTITY));
        let lilac = [0.44, 0.49, 1.0];
        let out = nc.magenta(lilac, white, 1.0);
        let (a, b) = ([0, 1, 2].map(|i| lilac[i] * WB[i]), [0, 1, 2].map(|i| out[i] * WB[i]));
        let level = a.iter().sum::<f32>() / white.iter().sum::<f32>();
        for i in 0..3 {
            let want = a[i] + (white[i] * level - a[i]) * NEAR_CLIP_MAGENTA_FADE;
            assert!((b[i] - want).abs() < 1e-4, "{lilac:?} -> {out:?}: channel {i} {} against {want}", b[i]);
        }
        let half = faded(lilac, nc.magenta(lilac, white, 0.5), white);
        assert!((half - 0.5 * NEAR_CLIP_MAGENTA_FADE).abs() < 1e-3, "half an area moves {half}");
        let under = [0.44, 0.49, 0.985];
        let step = faded(lilac, out, white) - faded(under, nc.magenta(under, white, 1.0), white);
        assert!(step.abs() < 0.1 * NEAR_CLIP_MAGENTA_FADE, "the move steps by {step} where blue clips");
        for (p, area) in [(lilac.map(|v| v / 4.0), 1.0), ([1.0, 0.45, 1.0], 1.0), ([0.2, 0.5, 1.0], 1.0), (lilac, 0.0)] {
            assert!(same_bits(nc.magenta(p, white, area), p), "{p:?} in an area of {area}");
        }
    }

    /// Every pixel whose blue lies under [`NEAR_CLIP_MAGENTA_ONSET`], every pixel that isn't magenta light (warm light,
    /// a pale sky, foliage, a blue light) and every broken one comes back from [`NearClip::magenta`] bit for bit.
    #[test]
    fn under_blues_onset_off_magenta_light_and_broken_pixels_are_bit_identical() {
        let (nc, white) = (near(), clipped_white(&lcc_color::Mat3::IDENTITY));
        let mut seed = 0x6c07_8965_u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % 10_000) as f32 / 10_000.0
        };
        for _ in 0..10_000 {
            let p = [next() * 1.2, next() * 1.2, next() * NEAR_CLIP_MAGENTA_ONSET];
            assert!(same_bits(nc.magenta(p, white, 1.0), p), "{p:?}");
        }
        for p in
            [[0.98, 0.9, 0.5], [0.4, 0.97, 1.0], [0.3, 0.9, 0.95], [0.2, 0.5, 1.0], [f32::INFINITY, 0.4, 1.0], [0.5, -0.1, 1.0], [0.5, f32::NAN, 1.0]]
        {
            assert!(same_bits(nc.magenta(p, white, 1.0), p), "{p:?}");
        }
        assert!(same_bits(nc.magenta([0.44, 0.49, 1.0], white, f32::NAN), [0.44, 0.49, 1.0]), "a broken area weight");
    }

    /// The warm move is for warm and red light: a red patch with red clipped and blue 0.6 stops over green (white-balanced)
    /// takes it, as Lightroom Classic renders such a patch pale (round24's magenta chart at +3.35 EV), while magenta with
    /// blue 2 stops over green, which Lightroom keeps at full chroma, comes back bit for bit ([`NEAR_CLIP_MAGENTA_AT`]).
    #[test]
    fn red_light_near_the_clip_takes_the_warm_move_and_magenta_keeps_its_colour() {
        let nc = near();
        let red = [1.05, 0.42, 0.36];
        let moved = nc.pixel(red, [true, false, false]);
        assert_eq!(moved[0], red[0], "the clipped red stays");
        assert!(moved[1] > red[1] + 0.005, "green comes up: {moved:?}");
        let magenta = [1.05, 0.44, 0.97];
        assert!(same_bits(nc.pixel(magenta, [true, false, false]), magenta));
    }

    /// Through the whole step: a lilac area with only blue clipped takes the magenta move on top of the rebuild, and the
    /// unclipped lilac beside it part of it, fading out away from the area without a jump; a thin line of the same
    /// clipped lilac keeps its own colour without the move, as Lightroom Classic keeps such lines in their light's
    /// colour; a magenta area with red clipped keeps the rebuild's colour (Lightroom keeps those at full chroma).
    #[test]
    fn only_blue_clipped_magenta_takes_the_magenta_move_after_the_rebuild() {
        let nc = near();
        let white = clipped_white(&lcc_color::Mat3::IDENTITY);
        // blue clipped area (x 8-55), a blue clipped line (x 80-81), red clipped area (x 104-119); the rest just under
        let raw = Rgb32f::from_fn(128, 64, |x, y| {
            let rows = (8..56).contains(&y);
            match x {
                8..56 if rows => [0.44, 0.49, 1.0],
                80..82 if rows => [0.44, 0.49, 1.0],
                104..120 if rows => [1.0, 0.44, 0.9],
                96.. => [0.97, 0.43, 0.88],
                _ => [0.42, 0.47, 0.97],
            }
        });
        let how = lcc_raw::highlight::Rebuild { headroom: 0.0, rim_hue: true };
        let mut ours = raw.clone();
        model().rebuild_highlights_near_clip(&mut ours, None, how, &nc);
        let mut rebuilt = raw.clone();
        let colour = |p: [f32; 3]| nc.pixel(p, [false; 3]);
        lcc_raw::highlight::reconstruct_how_rim(&mut rebuilt, WB, HIGHLIGHT_CLIP, white, how, None, Some(&colour));
        let moved = |x: usize| faded(rebuilt.get(x, 32), ours.get(x, 32), white);
        assert!((moved(32) - NEAR_CLIP_MAGENTA_FADE).abs() < 0.01, "inside the blue-clipped area: {}", moved(32));
        assert!(moved(56) > 0.0 && moved(56) < moved(32), "beside it: {}", moved(56));
        for x in 40..76 {
            assert!((moved(x + 1) - moved(x)).abs() < 0.3 * NEAR_CLIP_MAGENTA_FADE, "a jump at x {x}: {} -> {}", moved(x), moved(x + 1));
        }
        assert_eq!(moved(70), 0.0, "away from the area");
        assert_eq!(ours.get(80, 32), raw.get(80, 32), "the thin line keeps its own colour");
        assert_eq!(ours.get(112, 32), nc.pixel(rebuilt.get(112, 32), [true, false, false]), "red clipped: the rebuild's");
    }

    /// Pixels whose raw channels all lie under the onset come out of the whole step (rebuild included) bit for bit as
    /// they did before the near-clip colour existed, clipped areas next to them or not.
    #[test]
    fn under_the_onset_the_step_changes_nothing_anywhere_in_the_picture() {
        let raw = Rgb32f::from_fn(96, 64, |x, y| match (x / 24, y % 3) {
            (0, _) => [0.3, 0.2, 0.1],
            (1, k) => [0.1 + 0.07 * k as f32, 0.33, 0.2],
            (2, _) => [0.95, 0.88, 0.2],
            _ => [1.0, 1.0, 0.3],
        });
        let how = lcc_raw::highlight::Rebuild { headroom: 0.0, rim_hue: true };
        let mut before = raw.clone();
        model().rebuild_highlights(&mut before, how);
        let mut after = raw.clone();
        model().rebuild_highlights_near_clip(&mut after, None, how, &near());
        let mut low = 0;
        for ((r, b), a) in raw.data.iter().zip(&before.data).zip(&after.data) {
            if r.iter().all(|&v| v < 0.338) {
                low += 1;
                assert!(same_bits(*a, *b), "{r:?}: {b:?} -> {a:?}");
            }
        }
        assert_eq!(low, 48 * 64);
        // warm light near the clip does move
        assert_ne!(after.get(60, 10), before.get(60, 10));
    }

    #[test]
    fn clipped_channels_read_values_and_the_mask() {
        let img = Rgb32f::from_fn(3, 1, |x, _| [[0.5, 0.5, 0.5], [0.995, 0.995, 0.5], [0.5, 0.5, 0.5]][x]);
        assert_eq!(CameraColourModel::clipped_channels(&img, None), vec![0, CLIPPED_R | CLIPPED_G, 0]);
        assert_eq!(CameraColourModel::clipped_channels(&img, Some(&[0, 0, CLIPPED_G])), vec![0, CLIPPED_R | CLIPPED_G, CLIPPED_G]);
        // a mask of the wrong length is ignored
        assert_eq!(CameraColourModel::clipped_channels(&img, Some(&[1])), vec![0, CLIPPED_R | CLIPPED_G, 0]);
    }
}

/// `rgb` (linear Rec.2020) as decoding leaves it for the stages after: negative channels kept, non-finite ones zero.
/// Near black, negative channels are sensor noise through the colour matrix, and keeping them keeps the noise zero-mean
/// until noise reduction and the output's gamut mapping (which moves a colour toward its luminance until it is in
/// range) deal with it. Clamping each channel at zero here kept only the positive half of every channel's noise:
/// through a saturating camera matrix (red row 3.5, −2.4, −0.1 on a NIKON D780 profile) red and blue have the widest
/// noise, so pushed shadows and dark frames came out magenta (a black frame pushed 4 EV rendered at sRGB (64, 28, 65)
/// in its darkest 40%, (2, 4, 4) without the clamp). Moving each such colour toward its luminance instead still left
/// it pink, at (34, 14, 22): any per-pixel rule that treats pixels by the sign of their noise biases the mean.
///
/// Each channel goes through `lcc_raster::finite_sample`, the one "finite, else bound" rule for float samples of a
/// picture: NaN and −∞ are 0, +∞ is the largest finite half float (a blown highlight stays bright, never black).
fn finite(rgb: [f32; 3]) -> [f32; 3] {
    rgb.map(lcc_raster::finite_sample)
}

/// The white-balanced camera RGB that `model` (white-balanced camera RGB → linear Rec.2020) renders
/// neutral, as bright as it renders `[1, 1, 1]`: what fully clipped highlights are rebuilt to, so they come out
/// neutral whatever the colour model does to the camera's own neutral (a look fitted to the camera's JPEG or a
/// camera profile often tints it by a few per cent, which any darkening of the highlights would show).
/// `[1, 1, 1]` (the camera's own neutral, as before this existed) when the model can't be trusted with it: not
/// invertible or nearly so, an answer far from the camera's neutral (a sane colour model moves white by a few per
/// cent), or one that isn't neutral through the `f32` matrix the decode applies.
pub(crate) fn clipped_white(model: &lcc_color::Mat3) -> [f32; 3] {
    const CAMERA: [f32; 3] = [1.0; 3];
    /// Largest condition number (max row sum norm) of a model trusted for this.
    const CONDITION: f64 = 1e3;
    /// Largest factor between the answer and the camera's neutral, per channel.
    const SPREAD: f64 = 4.0;
    let norm = |m: &lcc_color::Mat3| m.0.iter().map(|row| row.iter().map(|v| v.abs()).sum::<f64>()).fold(0.0, f64::max);
    let Some(inverse) = model.inverse() else { return CAMERA };
    let condition = norm(model) * norm(&inverse);
    if !condition.is_finite() || condition > CONDITION {
        return CAMERA;
    }
    let luma = |v: [f64; 3]| {
        let c = model.apply(v);
        (0..3).map(|i| c[i] * f64::from(lcc_color::LUMA_2020[i])).sum::<f64>()
    };
    let n = inverse.apply([1.0; 3]);
    let (target, own) = (luma([1.0; 3]), luma(n));
    if !(target > 0.0 && own > 0.0 && target.is_finite() && own.is_finite()) {
        return CAMERA;
    }
    let white = n.map(|v| v * target / own);
    if !white.iter().all(|v| v.is_finite() && (1.0 / SPREAD..=SPREAD).contains(v)) {
        return CAMERA;
    }
    let white = white.map(|v| v as f32);
    // neutral through the matrix as the decode applies it
    let m = model.to_f32();
    let out: [f32; 3] = std::array::from_fn(|i| m[i][0] * white[0] + m[i][1] * white[1] + m[i][2] * white[2]);
    let (lo, hi) = (out[0].min(out[1]).min(out[2]), out[0].max(out[1]).max(out[2]));
    if lo > 0.0 && hi.is_finite() && hi - lo <= 1e-3 * hi { white } else { CAMERA }
}

/// The largest block size to bin a raw's mosaic by for a source of at most `max_edge` pixels:
/// the binned image must keep at least 90 % of `max_edge` (a 16 MP sensor still bins 2× for the
/// 2560 px preview). X-Trans can only bin 3× (its 6×6 pattern), and its full demosaic is ~5× the
/// cost of Bayer's, so 3× is accepted down to 75 % (a 24 MP X-Trans preview is then ~2000 px
/// instead of a ~1.2 s full demosaic; zooming in still uses the full-size source).
/// `None` = demosaic at full size.
pub fn bin_factor(raw: &lcc_raw::RawImage, max_edge: usize) -> Option<usize> {
    let need = (max_edge.saturating_mul(9) / 10).max(1);
    let need3 = (max_edge.saturating_mul(3) / 4).max(1);
    [8usize, 6, 4, 3, 2].into_iter().find(|&k| {
        let long = binned_long_edge(raw, k);
        raw.can_bin(k) && (long / k >= need || (k == 3 && !raw.can_bin(2) && long / k >= need3))
    })
}

/// The long side, before binning, of the picture a `k`-binned develop of `raw` bins: its default crop, or the whole active
/// area when the crop does not hold a block ([`lcc_raw::Rect::default_crop`] with the block size, the rule
/// `RawImage::develop_binned` itself applies), so the factor a caller picks is for the picture it gets.
fn binned_long_edge(raw: &lcc_raw::RawImage, k: usize) -> usize {
    let c = raw.crop.default_crop(raw.active_area.width, raw.active_area.height, k);
    c.width.max(c.height)
}

/// The block an export bins a raw by ([`crate::media::LoadOptions::keep_binned`], #1377): the smallest that the
/// sensor allows and that leaves at least `edge` pixels on the long side. Smallest, not largest: a box over a larger
/// block aliases the detail between its own Nyquist limit and the output's (the `bin_sharpness` example's zone
/// plate: SSIM 0.96 against a full demosaic with a block of 4 at 1024 px from 45 MP, 0.998 with a block of 2).
pub fn export_bin_factor(raw: &lcc_raw::RawImage, edge: usize) -> Option<usize> {
    [2usize, 3, 4, 6, 8].into_iter().find(|&k| raw.can_bin(k)).filter(|&k| binned_long_edge(raw, k) / k >= edge.max(1))
}

/// Decode a file into a linear Rec.2020 image no larger than `max_edge`, oriented.
///
/// Runs on a rayon worker: its many short parallel loops then start on the worker's own queue
/// instead of each one waking the pool from outside and waiting for it (which costs more than the
/// loops themselves when the machine is busy).
pub fn load_bytes(bytes: &[u8], max_edge: usize) -> Result<(Rgb32f, SourceInfo), String> {
    load_bytes_with(bytes, max_edge, LoadOptions::default())
}

/// The noise of `raw`, a merge of the kind `source`, under the white-balance multipliers `wb` its development applies: measured
/// on its stored samples as the kind of merge makes them. `None` when they can't say ([`LinearNoise::measure`]).
fn merge_noise(raw: &lcc_raw::RawImage, source: LinearSource, wb: [f32; 3]) -> Option<LinearNoise> {
    let view = raw.linear_view()?;
    let structure = match source {
        LinearSource::Nefx | LinearSource::PixelShift => Structure::Independent,
        LinearSource::Hdr | LinearSource::HdrPanorama | LinearSource::Panorama => Structure::DemosaicedWarped,
    };
    let sample = |x: usize, y: usize| view.at(x, y);
    let samples = LinearSamples { width: view.width, height: view.height, multipliers: wb, floor: view.floor(), sample };
    LinearNoise::measure(&samples, structure)
}

/// [`load_bytes`] with the photo's settings the decode depends on.
pub fn load_bytes_with(bytes: &[u8], max_edge: usize, options: LoadOptions) -> Result<(Rgb32f, SourceInfo), String> {
    rayon::scope(|_| load_bytes_now(std::borrow::Cow::Borrowed(bytes), max_edge, None, options, false).map(|(img, _, info, _)| (img, info)))
}

/// `SourceInfo::white_scale` of the raw file at `path` developed with `options`: what a base curve divides the scene
/// value by (see `lcc_pipeline::tone::ToneMap::film`). A full decode sets it itself; this is for a source that was
/// loaded without it (a smart preview keeps the developed pixels, not the colour model), so the preview and the full
/// render of one photo read the same value. It decodes the file once at a small size (the colour model is chosen the
/// way every decode chooses it) and remembers the answer for the file as it was (path, size, modification time) and
/// the options that change the colour model. `None`: the file is not readable or is not a raw.
pub fn white_scale_of(path: &str, options: LoadOptions) -> Option<f32> {
    film_inputs_of(path, options).and_then(|(w, _)| w)
}

/// [`white_scale_of`] and `SourceInfo::green_probe` of the file (one decode, remembered together): the answer of
/// [`film_inputs_lookup`], with the three ways of having none (not a raw, does not decode, not read) all `None`. A caller
/// that must tell them apart asks [`film_inputs_lookup`].
pub fn film_inputs_of(path: &str, options: LoadOptions) -> Option<KnownFilm> {
    film_inputs_lookup(path, options).known()
}

/// What one ask for a file's film inputs came to: the inputs, or which of three reasons there are none.
#[derive(Clone, Debug, PartialEq)]
pub enum FilmLookup {
    /// The file was read and is a raw: its white scale and green probe (each `None` where the decode did not set one).
    Answer(KnownFilm),
    /// The file was read and decoded and is not a raw: it has no colour model to ask about. That is an answer.
    NotRaw,
    /// The file was read and did not decode (the decoder's reason). Not necessarily for good: a decode also fails for
    /// want of memory, which a later ask may have. Remembered for [`UNDECODABLE_RETRY`] only.
    Undecodable(String),
    /// The file could not be read (no stamp, an I/O error, an unplugged drive, not a regular file, over the size cap):
    /// nothing is known about it, and nothing is remembered.
    Unread,
}

impl FilmLookup {
    /// The inputs, when there are some: the one place the three ways of having none (not a raw, does not decode, not
    /// read) are taken together, by every caller that has nothing better to do with any of them than render without.
    pub fn known(&self) -> Option<KnownFilm> {
        match self {
            FilmLookup::Answer(found) => Some(*found),
            FilmLookup::NotRaw | FilmLookup::Undecodable(_) | FilmLookup::Unread => None,
        }
    }

    /// Whether this is the file's answer, as against a failure to get one: a raw's inputs, or that it has none to give
    /// (a file that is not a raw never will). Not a file that did not decode or could not be read: that may have been
    /// the machine's (no memory just then, a half-copied file, a drive not there yet), and a later ask may find the
    /// inputs, so a picture made without them is not a picture to keep.
    pub fn is_settled(&self) -> bool {
        matches!(self, FilmLookup::Answer(_) | FilmLookup::NotRaw)
    }
}

/// The film inputs of a file: the white scale and the green probe ([`lcc_pipeline::SourceInfo`]).
pub type KnownFilm = (Option<f32>, Option<[f32; 3]>);

/// The film inputs of the file at `path`, and which of the ways of having none it is ([`FilmLookup`]).
///
/// The file is read like any load ([`fs_load`]: a regular file only, under the memory gate, at most
/// [`crate::bounded_read::MAX_MEDIA_BYTES`]). What is remembered, for the file as it was (size and modification time to
/// the nanosecond) and the options that change the colour model:
/// - its answer, and that it is not a raw, until the file's stamp changes. A rewrite has a new stamp wherever the
///   filesystem keeps a modification time; on one that keeps none, or none before 1970, the stamp cannot tell two states
///   of one size apart ([`stamp_tells_rewrites`]), so there the answer is believed for [`UNDECODABLE_RETRY`] only, as a
///   failure is, and asked again after it;
/// - that it does not decode, for [`UNDECODABLE_RETRY`] and no longer. Every render of a photo whose source is a smart
///   preview asks, and an unchanged corrupt file would otherwise be read and fail again each time; but a decode fails
///   for process-state reasons too (the allocator refusing, a half-copied file), so the failure is not for good: after
///   the interval the file is decoded again. Each failure remembered is logged with the count of them so far.
///
/// A file that cannot be read is not remembered: it is asked again next time. A file whose stamp changed while it was
/// read (replaced between the stat and the read) is answered but not remembered under the stamp it had before. The
/// time a failure or an answer is remembered from is the time its lookup came back, not the time it was asked: a lookup
/// that waited a minute for memory is not stale when it arrives.
pub fn film_inputs_lookup(path: &str, options: LoadOptions) -> FilmLookup {
    film_inputs_lookup_in(known_film(), path, options)
}

/// [`film_inputs_lookup`] against `memo`: the process's own is the only one outside a test, and a test's is what lets the
/// memo's bound be driven past its cap without every other test's files in it. The cap is set here and nowhere else.
fn film_inputs_lookup_in(memo: &FilmMemo, path: &str, options: LoadOptions) -> FilmLookup {
    film_inputs_lookup_with(memo, path, options, crate::camera_profiles::cache_key(), web_time::Instant::now, || {})
}

/// [`film_inputs_lookup_in`] with the installed camera profiles' key (`profiles`), `clock` for the time and `after_stat`
/// run once the file has been statted and before it is read (seams for a test: the profiles' key, which other tests
/// move at any moment, a clock it moves by hand, and a file replaced in the window the memo's guard is for).
fn film_inputs_lookup_with(
    memo: &FilmMemo,
    path: &str,
    options: LoadOptions,
    profiles: u64,
    clock: impl Fn() -> web_time::Instant,
    after_stat: impl FnOnce(),
) -> FilmLookup {
    let Some(stamp) = file_stamp(path) else { return FilmLookup::Unread };
    after_stat();
    let key = known_film_key(path, stamp, &options, profiles);
    let options = LoadOptions { path: Some(path.to_string()), ..options };
    film_inputs_remembered(
        memo,
        MAX_KNOWN_FILM_INPUTS,
        key,
        stamp_tells_rewrites(&stamp),
        clock,
        || file_stamp(path) == Some(stamp),
        || {
            // (the outer error is the read's, the inner one the decode's)
            match fs_load(path, 96, |bytes| Ok::<_, String>(load_bytes_with(&bytes, 96, options))) {
                Err(_) => FilmLookup::Unread,
                Ok(Err(why)) => FilmLookup::Undecodable(why),
                // a decoded file that is not a raw has no colour model to ask about: that is an answer
                Ok(Ok((_, info))) => match info.raw {
                    true => FilmLookup::Answer((info.white_scale, info.green_probe)),
                    false => FilmLookup::NotRaw,
                },
            }
        },
    )
}

/// How long a file that did not decode is taken to be undecodable before it is decoded again, and how long an answer is
/// believed for a file whose stamp cannot tell its rewrites apart ([`stamp_tells_rewrites`]). Long enough that the
/// renders of one photo (one per slider tick) do not each read and decode a corrupt file; short enough that a failure the
/// machine caused (no memory just then) is not the photo's for the life of the process, and a same-size rewrite the stamp
/// cannot see is seen.
pub const UNDECODABLE_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// What [`FilmMemo`] holds for one file: what the ask found (an answer, that it is not a raw, or that it did not decode:
/// never that it could not be read), when, and whether the stamp it was made under can tell the file's rewrites apart.
struct Remembered {
    found: FilmLookup,
    at: web_time::Instant,
    tells_rewrites: bool,
}

impl Remembered {
    /// For how long this is believed: a failure, and an answer the stamp cannot vouch for, for [`UNDECODABLE_RETRY`]; an
    /// answer under a stamp that changes when the file does, until the key (the stamp) changes (`None`).
    fn lasts(&self) -> Option<std::time::Duration> {
        match (&self.found, self.tells_rewrites) {
            (FilmLookup::Undecodable(_), _) | (_, false) => Some(UNDECODABLE_RETRY),
            _ => None,
        }
    }

    /// What was found, unless it has aged out at `now` (strictly inside the interval it is believed; at the interval the
    /// file is asked again).
    fn still_good_at(&self, now: web_time::Instant) -> Option<FilmLookup> {
        match self.lasts() {
            Some(lasts) if now.saturating_duration_since(self.at) >= lasts => None,
            _ => Some(self.found.clone()),
        }
    }
}

/// What [`film_inputs_lookup`] remembers, by [`known_film_key`], and how many failures it has remembered.
#[derive(Default)]
struct FilmMemo {
    entries: std::sync::Mutex<std::collections::HashMap<String, Remembered>>,
    failures: std::sync::atomic::AtomicUsize,
}

impl FilmMemo {
    fn entries(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, Remembered>> {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// What the memo says of `key` at `now`: nothing if it holds no entry or what it holds has aged out.
    fn recall(&self, key: &str, now: web_time::Instant) -> Option<FilmLookup> {
        self.entries().get(key)?.still_good_at(now)
    }
    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries().len()
    }
    #[cfg(test)]
    fn holds(&self, key: &str) -> bool {
        self.entries().contains_key(key)
    }
    /// How many failures this memo has remembered (one per entry made, a retried failure that fails again counted again):
    /// what the log line of each says is its number.
    #[cfg(test)]
    fn failures(&self) -> usize {
        self.failures.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The answer for `key` in `memo`, or what `look` finds. An answer (a raw's inputs, or that it is not a raw) and a file that
/// did not decode are remembered ([`Remembered::lasts`]; a failure is logged and counted); a file that could not be read
/// is not. They are remembered from the time `clock` gives when `look` has come back, not from the time of the ask: a
/// lookup that waited for memory or decoded for longer than the interval must not arrive expired. `tells_rewrites`: the
/// stamp `key` was made of changes when the file does ([`stamp_tells_rewrites`]). Nothing is remembered if `current`
/// says the file is no longer as it was when `key` was made (it was replaced between the stat and the read: the answer
/// is for contents the key does not name). The memo holds at most `cap` entries ([`remember_capped`]). `look` and
/// `current` run without the memo locked.
fn film_inputs_remembered(
    memo: &FilmMemo,
    cap: usize,
    key: String,
    tells_rewrites: bool,
    clock: impl Fn() -> web_time::Instant,
    current: impl FnOnce() -> bool,
    look: impl FnOnce() -> FilmLookup,
) -> FilmLookup {
    if let Some(known) = memo.recall(&key, clock()) {
        return known;
    }
    let found = look();
    if matches!(found, FilmLookup::Unread) || !current() {
        return found;
    }
    // (after the work, whatever it took)
    let entry = Remembered { found: found.clone(), at: clock(), tells_rewrites };
    if let FilmLookup::Undecodable(why) = &found {
        let so_far = memo.failures.fetch_add(1, std::sync::atomic::Ordering::Relaxed).saturating_add(1);
        log::warn!(
            "{}: does not decode ({why}); not decoded again for {} s (failure {so_far} remembered since the app started)",
            key.split('\u{1}').next().unwrap_or_default(),
            UNDECODABLE_RETRY.as_secs()
        );
    }
    remember_capped(&mut memo.entries(), cap, key, entry);
    found
}

/// How many files [`film_inputs_lookup`] remembers before it forgets them all and starts again: a library of tens of
/// thousands of raws with base curves would otherwise grow the memo for the life of the process.
const MAX_KNOWN_FILM_INPUTS: usize = 4096;

/// What [`film_inputs_lookup`] remembers.
fn known_film() -> &'static FilmMemo {
    static KNOWN: std::sync::OnceLock<FilmMemo> = std::sync::OnceLock::new();
    KNOWN.get_or_init(Default::default)
}

/// The key a [`film_inputs_lookup`] answer is remembered under: the file as it was (`stamp`: [`file_stamp`]), everything
/// that changes the colour model it is decoded with ([`LoadOptions::colour_model_key`]) and the installed camera
/// profiles (`profiles`: [`crate::camera_profiles::cache_key`]).
fn known_film_key(path: &str, stamp: FileStamp, options: &LoadOptions, profiles: u64) -> String {
    format!("{path}\u{1}{stamp:?}\u{1}{}\u{1}{profiles}", options.colour_model_key())
}

/// Insert into a memo that holds at most `cap` entries: a full one is emptied first (the entries are cheap to work out
/// again; remembering the newest matters more than which old ones go).
fn remember_capped<V>(map: &mut std::collections::HashMap<String, V>, cap: usize, key: String, value: V) {
    if map.len() >= cap && !map.contains_key(&key) {
        map.clear();
    }
    map.insert(key, value);
}

/// A file's size and its modification time in nanoseconds since 1970 (`None`: the filesystem gives none, or it is before 1970).
pub(crate) type FileStamp = (u64, Option<u128>);

/// The file's size and modification time to the nanosecond: what a memo of something worked out from the file's
/// contents is keyed by (where the filesystem keeps nanoseconds, a rewrite of the same size within one second still
/// changes it; a FAT-family one keeps two seconds, so it does not). `None`: the file can't be statted. The time is `None`
/// where the filesystem gives none or it is before 1970, and that matches every state of the file at that size
/// ([`stamp_tells_rewrites`] says so, for whoever must not believe such a stamp for long).
fn file_stamp(path: impl AsRef<std::path::Path>) -> Option<FileStamp> {
    let m = std::fs::metadata(path).ok()?;
    let nanos = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos());
    Some((m.len(), nanos))
}

/// Whether `stamp` changes when the file is rewritten at the same size: it holds a time. A stamp without one (the
/// filesystem gives none, or it is before 1970) is the same for every state of the file at that size, so what is
/// remembered under it must be asked again after a while ([`UNDECODABLE_RETRY`]) and cannot be believed for good (the memo of film
/// inputs does that). The one definition of what a stamp can vouch for.
fn stamp_tells_rewrites(stamp: &FileStamp) -> bool {
    stamp.1.is_some()
}

/// Which version of the file at `path` this is, as the one number a cache key holds ([`file_stamp`] hashed): another
/// number when the file is rewritten or replaced, the same one while it is not. 0 when the file can't be statted (never a
/// version, so "no version known" and "a version" cannot be taken for each other). A file with no usable time
/// ([`stamp_tells_rewrites`]) has the version of its size alone, and a rewrite at the same size is not another version: the
/// limit of the stamp, which no key built on it can lift. What a picture made from a file that
/// stands in for an original is kept under ([`crate::media::KeyTerms::stand_in_file`]): the same definition of "the same
/// file" the film-input memo uses.
pub(crate) fn file_version(path: impl AsRef<std::path::Path>) -> u64 {
    let Some((len, nanos)) = file_stamp(path) else { return 0 };
    let mut k = lcc_preview::Hasher128::new();
    k.u64(len);
    match nanos {
        Some(n) => k.u64(1).u64(n as u64).u64((n >> 64) as u64),
        None => k.u64(0),
    };
    k.finish().0 as u64 | 1
}

/// [`load_bytes`] taking the file's bytes: a raw file's bytes are freed as soon as it is decoded
/// (less memory held while it is developed).
pub fn load_vec(bytes: Vec<u8>, max_edge: usize) -> Result<(Rgb32f, SourceInfo), String> {
    load_vec_with(bytes, max_edge, LoadOptions::default())
}

/// [`load_vec`] with the photo's settings the decode depends on.
pub fn load_vec_with(bytes: Vec<u8>, max_edge: usize, options: LoadOptions) -> Result<(Rgb32f, SourceInfo), String> {
    rayon::scope(move |_| load_bytes_now(std::borrow::Cow::Owned(bytes), max_edge, None, options, false).map(|(img, _, info, _)| (img, info)))
}

/// [`load_vec_with`] for a thumbnail: a DNG that keeps reduced-resolution copies of its raw image (Lightroom's HDR and
/// panorama merges) develops the smallest that covers `max_edge` instead of the whole image. The flag says whether
/// it did: such a picture is not the full image, and an export never renders from it.
pub fn load_vec_reduced(bytes: Vec<u8>, max_edge: usize, options: LoadOptions) -> Result<(Rgb32f, SourceInfo, bool), String> {
    rayon::scope(move |_| {
        load_bytes_now(std::borrow::Cow::Owned(bytes), max_edge, None, options, true).map(|(img, _, info, reduced)| (img, info, reduced))
    })
}

/// Whether a reduced decode of this raw ([`lcc_raw::decode_reduced`]) looks like its full decode: always for a DNG's
/// stored reduced copies; for a C-RAW CR3 only when its camera reads with lcc-raw
/// ([`crate::raw_decoder::reads_with_lcc`]), whose decoder the reduced decode is.
fn reduced_matches_full(bytes: &[u8]) -> bool {
    lcc_raw::probe(bytes) != Some(lcc_raw::RawFormat::Cr3) || crate::raw_decoder::reads_with_lcc(bytes)
}

/// [`load_vec_reduced`] only where the raw decodes at a reduced size for `max_edge` (a C-RAW CR3's coarsest wavelet
/// levels, [`lcc_raw::reduces_for`]): the loupe's quick picture between its thumbnail and its sharp render. `Err` for
/// every other file, before anything is decoded, so no second full decode runs beside the sharp render's.
pub fn load_vec_reduced_only(bytes: Vec<u8>, max_edge: usize, options: LoadOptions) -> Result<(Rgb32f, SourceInfo, bool), String> {
    if !lcc_raw::reduces_for(&bytes, max_edge) || !reduced_matches_full(&bytes) {
        return Err("no reduced decode for this file".into());
    }
    load_vec_reduced(bytes, max_edge, options)
}

/// [`load_vec`] that also develops the photo's cached denoised picture (`spec`) from the same decode: the plain
/// picture, the denoised one (`None` when it cannot be read or does not fit this raw: the plain one is then all
/// there is) and the source facts. Both pictures are the same size.
pub fn load_vec_pair(
    bytes: Vec<u8>,
    max_edge: usize,
    spec: &DenoiseSpec,
    options: LoadOptions,
) -> Result<(Rgb32f, Option<Rgb32f>, SourceInfo), String> {
    rayon::scope(move |_| {
        load_bytes_now(std::borrow::Cow::Owned(bytes), max_edge, Some(spec), options, false).map(|(img, twin, info, _)| (img, twin, info))
    })
}

/// How a raw is decoded beyond its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawOptions {
    /// The file's name, which names the camera body when the file has no serial number
    /// ([`crate::sensor_maps::body_key`]).
    pub file_name: Option<String>,
    /// Where the file is (remembered with its body: `crate::sensor_maps::body_of_path`).
    pub path: Option<String>,
    /// Correct hot, dead and stuck pixels (the photo's `sensor.pixelFix`): the camera body's known ones and the clear
    /// ones this photo shows, and add what it shows to the body's map (`learn`).
    pub pixel_fix: bool,
    /// Add what the photo shows to its camera body's map. Off for the frames of a merge: they use the body's confirmed
    /// pixels, but a merge learns nothing (a burst of frames is one scene, and a merge must not write the app's maps).
    pub learn: bool,
    /// Where the file's stored frame sits on the camera's sensor ([`window_place`]; Nikon's crop modes): the body's map
    /// is only used and added to for the same place. `None`: read it from the file.
    pub place: Option<crate::sensor_maps::Place>,
    /// Correct the clear defects this one photo shows, as well as the body's known ones. Off for the frames of a Pixel Shift
    /// series ([`repair_for_series`]): a photosite that one frame shows as an outlier may be light that fell on it in that
    /// frame only, and the series decides across its frames which photosites are defective.
    pub statistical: bool,
}

impl Default for RawOptions {
    fn default() -> Self {
        RawOptions { file_name: None, path: None, pixel_fix: true, learn: true, place: None, statistical: true }
    }
}

impl RawOptions {
    /// The options a decode with `options` uses (the file named by [`LoadOptions::path`]).
    pub fn of(options: &LoadOptions) -> RawOptions {
        match &options.path {
            Some(p) => RawOptions::for_path(p, options.pixel_fix),
            None => RawOptions { pixel_fix: options.pixel_fix, ..RawOptions::default() },
        }
    }

    /// The options for the file at `path`.
    pub fn for_path(path: &str, pixel_fix: bool) -> RawOptions {
        let name = std::path::Path::new(path).file_name().and_then(|n| n.to_str()).map(str::to_string);
        RawOptions { file_name: name, path: Some(path.to_string()), pixel_fix, ..RawOptions::default() }
    }
}

/// What decides a raw's repaired mosaic beyond its bytes: the photo's `sensor.pixelFix` and `detail.nrOutliers`
/// settings, which decoder reads its camera, and the corrections of its camera body's map. The plain development, the
/// denoiser's input (and so the denoised product's name, [`crate::denoise::product_key`]) and the frames of a merge
/// (and so the preview cache's key) must agree on all of them, or the denoised picture shows what the plain one has
/// already left out, or the other way round, or a cached frame outlives the setting it was made under.
///
/// It is a snapshot: whoever names a product or a cached frame by it decodes with the same value
/// ([`decode_repaired`], [`repair_for_merge`], [`crate::raw_decoder::decode_with`]), so a setting changed between the
/// two cannot leave a picture named for one repair holding another's.
///
/// [`MosaicRepair::default`] is the repair a photo nobody has edited gets: made from [`LoadOptions::default`], which is
/// made from the develop settings of a fresh raw ([`LoadOptions::fresh_raw`]); a test pins that these agree.
/// (`lcc_raw::defects::MergeRepair::default` is the library's own variant without a body map, a different algorithm:
/// see `tests_repair_defaults`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MosaicRepair {
    /// [`RawOptions::pixel_fix`].
    pub pixel_fix: bool,
    /// Replace single outlier photosites ([`lcc_raw::RawImage::suppress_hot_pixels`], `LoadOptions::outliers`).
    pub outliers: bool,
    /// What reads the photo's camera: the choice for that camera and not the other cameras' ([`crate::raw_decoder::reader_for`]).
    pub reader: crate::raw_decoder::Reader,
    /// The corrections of the photo's camera body that its decode applies ([`crate::media::corrections_term`]): it moves
    /// when a pixel is confirmed or the body's map takes another place, and not when another body's does, nor when the
    /// body's map first appears or learns a candidate. 0: no confirmed pixel can touch the photo.
    pub sensor: u64,
}

impl Default for MosaicRepair {
    /// The repair of a raw nobody has edited, of no particular camera or body: [`LoadOptions::default`]'s.
    fn default() -> Self {
        MosaicRepair::from_options(&LoadOptions::default(), crate::raw_decoder::Reader::default(), 0)
    }
}

impl MosaicRepair {
    fn from_options(options: &LoadOptions, reader: crate::raw_decoder::Reader, sensor: u64) -> MosaicRepair {
        MosaicRepair { pixel_fix: options.pixel_fix, outliers: options.outliers, reader, sensor }
    }

    /// What a decode of photo `p` with `options` repairs, reads with and corrects by: its camera's decoder and its
    /// body's corrections as they are now.
    pub fn of(options: &LoadOptions, p: &lcc_catalog::Photo) -> MosaicRepair {
        MosaicRepair::from_options(options, crate::raw_decoder::reader_for(&p.meta.camera), crate::media::photo_corrections(p))
    }

    /// Mix everything that changes the mosaic into a cache key.
    pub(crate) fn hash_into(&self, h: &mut lcc_preview::Hasher128) {
        h.str("mosaic").u64(u64::from(self.pixel_fix)).u64(u64::from(self.outliers)).u64(self.reader.key()).u64(self.sensor);
    }
}

/// Where a raw file's stored frame sits on its camera's full sensor, from the file's own header: Nikon's maker note says,
/// and only a window of the size of the active area or of the stored frame counts (`lcc_raw::read_sensor_window`).
/// What the file did say decides:
/// - a window of the active area's size: [`Place::At`] its origin;
/// - a window of the stored frame's size, when the decoder trimmed the active area inside the frame (trailing masked
///   columns: the D5100 and D7000 write 8, and a dark right edge can be taken for them on any body): [`Place::At`] the
///   frame's origin. The maps' pixel coordinates are in the stored frame, so a trim that varies from file to file must
///   not change a photo's place (5 of 38 D7100 files in one catalog were refused before);
/// - nothing (a camera that doesn't record one): [`Place::Unstated`], and a map is matched by size alone, as before
///   windows were read ([`crate::sensor_maps::BodyMap::origin`]);
/// - a window of another size than both, or a tag that cannot be read: [`Place::Unplaced`]. The frame may be any crop
///   mode, so no map is applied to it and nothing is taught from it.
///
/// `raw` is the file decoded. Everything that places a photo on a body's maps asks
/// [`crate::sensor_maps::PhotoSensor::of_file`], which calls this.
pub(crate) fn window_place(raw: &lcc_raw::RawImage, bytes: &[u8]) -> crate::sensor_maps::Place {
    use crate::sensor_maps::Place;
    use lcc_raw::WindowRead;
    let a = raw.active_area;
    match lcc_raw::read_sensor_window(bytes, [a.width, a.height]) {
        WindowRead::Window(w) => Place::At(w.origin),
        WindowRead::NotStated => Place::Unstated,
        WindowRead::DoesNotMatchTheActiveArea(_) => {
            // (the active area must lie inside the stored frame: both ends checked, the numbers are the file's)
            let inside = a.x.checked_add(a.width).is_some_and(|e| e <= raw.width) && a.y.checked_add(a.height).is_some_and(|e| e <= raw.height);
            match lcc_raw::read_sensor_window(bytes, [raw.width, raw.height]) {
                WindowRead::Window(w) if inside => Place::At(w.origin),
                _ => Place::Unplaced,
            }
        }
        WindowRead::Unparsed => Place::Unplaced,
    }
}

/// A decoded raw's mosaic as every consumer of its samples must have it, before anything reads them: hot, dead and
/// stuck pixels corrected ([`repair_pixels`], when `opts.pixel_fix`), then the single outlier photosites replaced
/// (`outliers`, #1345). The plain development, the denoiser's input ([`decode_repaired`]) and the frames of a merge
/// ([`repair_for_merge`]) all repair through this one function, so a photo's denoised picture and its plain one start
/// from the same mosaic and a merge never carries a defect into every one of its frames. `bytes` are the file's, for the
/// place of its frame on the sensor. Readers that deliberately do not repair (the learning commands, DNG export, the
/// measuring tools) and why: `docs/sensor-defects.md`, "Who repairs, and who deliberately does not".
pub(crate) fn repair_decoded(raw: &mut lcc_raw::RawImage, bytes: &[u8], opts: &RawOptions, outliers: bool) -> lcc_pipeline::PixelRepair {
    let opts = RawOptions { place: Some(opts.place.unwrap_or_else(|| crate::sensor_maps::PhotoSensor::of_file(raw, bytes).place)), ..opts.clone() };
    let pixels = lcc_pipeline::meter::time("raw defects", || repair_pixels(raw, &opts));
    // single outlier photosites, replaced in the mosaic before anything is developed from it (#1345)
    if outliers {
        let t = web_time::Instant::now();
        let n = raw.suppress_hot_pixels();
        lcc_pipeline::meter::add("raw hot pixels", t.elapsed());
        if lcc_pipeline::profiling() {
            eprintln!("[profile] raw outliers: {n} photosites replaced in {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
        }
    }
    pixels
}

/// Decode `bytes` (the file at `path`) with its camera's decoder and repair the mosaic as `repair` says
/// ([`repair_decoded`]): the denoiser's input, the same mosaic the plain development of that photo starts from.
pub(crate) fn decode_repaired(bytes: &[u8], path: &str, repair: &MosaicRepair) -> lcc_raw::Result<(lcc_raw::RawImage, lcc_pipeline::PixelRepair)> {
    let mut raw = crate::raw_decoder::decode_with(bytes, &repair.reader)?;
    let pixels = repair_decoded(&mut raw, bytes, &RawOptions::for_path(path, repair.pixel_fix), repair.outliers);
    Ok((raw, pixels))
}

/// [`repair_decoded`] for a frame of a merge (a Pixel Shift frame, an HDR or panorama frame, a photo being enhanced):
/// the photo's own pixel repair and outlier settings, the body's confirmed pixels, and nothing learnt.
pub(crate) fn repair_for_merge(raw: &mut lcc_raw::RawImage, bytes: &[u8], path: &str, repair: &MosaicRepair) {
    let opts = RawOptions { learn: false, ..RawOptions::for_path(path, repair.pixel_fix) };
    repair_decoded(raw, bytes, &opts, repair.outliers);
}

/// [`repair_for_merge`] for a frame of a Pixel Shift series: the body's confirmed pixels (its map, `pixel_fix`) and
/// nothing a single frame decides. The frames of one series show one scene through a sensor that moves by whole
/// photosites, so a speck that falls on one photosite in one frame looks exactly like a hot photosite there, and
/// replacing it (the statistical pixel repair, the outlier pass) punches a hole into the merged speck. The series decides
/// instead ([`series_defects`]): a photosite that is an outlier in most of its frames is defective, and only those are
/// replaced ([`lcc_raw::RawImage::replace_photosites`]).
pub(crate) fn repair_for_series(raw: &mut lcc_raw::RawImage, bytes: &[u8], path: &str, repair: &MosaicRepair) {
    let opts = RawOptions { learn: false, statistical: false, ..RawOptions::for_path(path, repair.pixel_fix) };
    repair_decoded(raw, bytes, &opts, false);
}

/// The share of a series' frames a photosite must be an outlier in to count as defective: three quarters (12 of 16).
/// Measured on four real 16-shot Z 8 series: the photosites that are an outlier in exactly n frames are tens of thousands
/// for n = 1 and fall steadily (56 000, 22 000, 8 500, 4 100, 1 800, 900, 400, 230, 94, 35, 22 for n = 1 to 11 in the
/// series with the most) to nothing: in the other three no photosite is an outlier in more than 7 frames. What stands
/// out of that tail is the photosites that are hot in (nearly) every frame: 5 at 12 or more frames with the body's map
/// applied first, 15 without it, 9 of them in all 16. 12 of 16 cuts where the tail ends.
const SERIES_DEFECT_SHARE: (usize, usize) = (3, 4);

/// How many of `frames` frames a photosite must be an outlier in to be defective ([`SERIES_DEFECT_SHARE`]); at least 2.
pub(crate) fn series_defect_quorum(frames: usize) -> usize {
    (frames * SERIES_DEFECT_SHARE.0).div_ceil(SERIES_DEFECT_SHARE.1).max(2)
}

/// The defective photosites of a series, found across its frames.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SeriesDefects {
    /// The stored frame's size the sites are in.
    pub size: [usize; 2],
    /// `(x, y)`, sorted.
    pub sites: Vec<(usize, usize)>,
    /// How many frames were looked at, and how many photosites were an outlier in at least one of them (for the profile).
    pub frames: usize,
    pub candidates: usize,
    /// How many photosites were an outlier in exactly `n` frames, `n` = index (index 0 unused): where the quorum cuts, for the profile.
    pub by_count: Vec<usize>,
}

/// Tally the outlier photosites each frame shows (`per_frame`, `(size, sites)` of every frame looked at) and keep those
/// that at least [`series_defect_quorum`] frames show, in frames of the same size. Pure counting: nothing is read here.
pub(crate) fn series_defects(per_frame: &[([usize; 2], Vec<(usize, usize)>)]) -> SeriesDefects {
    // (the size most frames have, the first frame's on a tie: a frame of another size cannot be compared place by place)
    let mut sizes: Vec<([usize; 2], usize)> = Vec::new();
    for (s, _) in per_frame {
        match sizes.iter_mut().find(|(t, _)| t == s) {
            Some((_, n)) => *n += 1,
            None => sizes.push((*s, 1)),
        }
    }
    let Some(&(size, _)) = sizes.iter().rev().max_by_key(|(_, n)| *n) else { return SeriesDefects::default() };
    let same: Vec<&Vec<(usize, usize)>> = per_frame.iter().filter(|(s, _)| *s == size).map(|(_, sites)| sites).collect();
    let mut seen: std::collections::HashMap<(usize, usize), usize> = std::collections::HashMap::new();
    for sites in &same {
        for &p in sites.iter() {
            *seen.entry(p).or_default() += 1;
        }
    }
    let need = series_defect_quorum(same.len());
    let mut sites: Vec<(usize, usize)> = seen.iter().filter(|&(_, &n)| n >= need).map(|(&p, _)| p).collect();
    sites.sort_unstable();
    let mut by_count = vec![0usize; same.len() + 1];
    for &n in seen.values() {
        if let Some(slot) = by_count.get_mut(n) {
            *slot += 1;
        }
    }
    SeriesDefects { size, sites, frames: same.len(), candidates: seen.len(), by_count }
}

/// What a photo tells the maps: a fingerprint of its samples and capture facts, and those facts.
pub fn shot_of(raw: &lcc_raw::RawImage) -> crate::sensor_maps::Shot {
    let m = &raw.metadata;
    let captured = m.capture_time.map(|t| t.to_iso());
    let mut h = lcc_raw::defects::sample_fingerprint(raw);
    let facts = captured
        .as_deref()
        .unwrap_or("")
        .bytes()
        .chain(m.exposure_time.unwrap_or(0.0).to_bits().to_le_bytes())
        .chain(m.iso.unwrap_or(0).to_le_bytes());
    for b in facts {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    crate::sensor_maps::Shot { fingerprint: h, captured, exposure: m.exposure_time, iso: m.iso, f_number: m.f_number.and_then(finite_f32) }
}

/// Hot, dead and stuck pixels of a decoded raw, before anything reads its samples: look for them (at the learning
/// threshold: those go to the body's map), then correct the body's confirmed ones and the clear ones found here.
pub fn repair_pixels(raw: &mut lcc_raw::RawImage, opts: &RawOptions) -> lcc_pipeline::PixelRepair {
    use lcc_raw::defects::{Fix, Thresholds, correct, detect, refine};
    let m = &raw.metadata;
    let body = crate::sensor_maps::body_key(m.serial_number.as_deref(), opts.file_name.as_deref());
    if let (Some(p), Some(b)) = (&opts.path, &body) {
        crate::sensor_maps::remember_path(p, b);
    }
    let c = raw.develop_crop(raw.active_area.width, raw.active_area.height);
    // (a caller that did not place the photo from its file leaves the place unstated: matched by size alone)
    let photo = crate::sensor_maps::PhotoSensor::of(raw, opts.place.unwrap_or(crate::sensor_maps::Place::Unstated));
    let base = lcc_pipeline::PixelRepair {
        on: false,
        body: body.clone(),
        orientation: raw.orientation,
        developed: [c.width, c.height],
        sensor: photo.sensor,
        model: photo.model.clone(),
        origin: photo.place.origin(),
        unplaced: photo.place == crate::sensor_maps::Place::Unplaced,
        ..Default::default()
    };
    if !opts.pixel_fix {
        return base;
    }
    let t0 = web_time::Instant::now();
    let found = detect(raw, &Thresholds::LEARN);
    // (the clear ones this photo shows, unless the caller leaves that to a comparison of frames)
    let strict = if opts.statistical { refine(raw, &found, &Thresholds::CORRECT) } else { Vec::new() };
    let mut fixes: Vec<Fix> = strict.iter().map(Fix::from).collect();
    let mut from_map = 0;
    let mut grow_truncated = false;
    let mut map_refusal = None;
    // (a body's map is of its sensor's mosaic at one place on its sensor: what it takes from the photo and gives to it
    // is decided by `sensor_maps` for every caller alike, three-sample data, another model or size and another crop
    // mode included, whatever body the name or serial number points at)
    if let Some(b) = body.as_ref() {
        if opts.learn {
            let outcome = crate::sensor_maps::learn_pixels_from(b, &photo, || shot_of(raw), &found.defects, found.overflow);
            if let crate::sensor_maps::PixelOutcome::Refused(why) = outcome {
                map_refusal = Some(why.key());
            }
        }
        match crate::sensor_maps::fixes_for_photo_checked(b, &photo) {
            Ok(known) => {
                from_map = known.len();
                fixes.extend(known.iter().copied());
                // a known pixel's cluster mates (they fail the single-photo checks one by one)
                if !known.is_empty() {
                    let grown = lcc_raw::defects::grow(raw, &known, &found);
                    grow_truncated = grown.truncated;
                    fixes.extend(grown.fixes);
                }
            }
            Err(why) => map_refusal = map_refusal.or(Some(why.key())),
        }
    }
    fixes.sort_by_key(|f| (f.y, f.x, f.s));
    fixes.dedup();
    let n = correct(raw, &fixes);
    if lcc_pipeline::profiling() {
        let cut = if grow_truncated { " (cluster growth cut short)" } else { "" };
        eprintln!(
            "[profile] pixels: {} found, {from_map} from the map, {n} corrected in {:.1} ms{cut}",
            strict.len(),
            t0.elapsed().as_secs_f64() * 1e3
        );
    }
    lcc_pipeline::PixelRepair { on: true, from_map: from_map as u32, found: strict.len() as u32, map_refusal, ..base }
}

/// The denoised camera RGB of `raw` from its cached product, as the plain development would have it: the default
/// crop, and `factor` × `factor` blocks averaged into one pixel when the plain one was binned (plain means: the
/// plain development's clip mask tells highlight reconstruction which of them held clipped samples). `None` when
/// the product is missing, damaged, made from something else or not the size of this raw's active area.
/// A denoised picture read for `spec`, or `None` when it cannot be (the photo is then rendered plain). A damaged file
/// (a strip failing its checksum) is also reported to the session through `spec.damage`, which stops counting the
/// photo as denoised (issue #1947); a missing or stale file is an ordinary cache miss and is not.
fn noted<T>(spec: &DenoiseSpec, r: Result<T, lcc_denoise::product::ProductError>) -> Option<T> {
    match r {
        Ok(v) => Some(v),
        Err(e @ lcc_denoise::product::ProductError::Damaged { .. }) => {
            spec.damage.report(&spec.product, e.to_string());
            None
        }
        Err(_) => None,
    }
}

fn denoised_camera_rgb(raw: &lcc_raw::RawImage, spec: &DenoiseSpec, factor: usize) -> Option<Rgb32f> {
    use lcc_denoise::product::{self, Window};
    let a = raw.active_area;
    let header = product::read_header_at(&spec.product).ok()?;
    if header.key != spec.key || (header.width, header.height) != (a.width, a.height) {
        return None;
    }
    if raw.opcodes.list3.is_empty() {
        let c = raw.develop_crop(a.width, a.height);
        let window = Window { x: c.x, y: c.y, width: c.width, height: c.height };
        noted(spec, product::read_window(&spec.product, &spec.key, Some(window), factor, None))
    } else if factor <= 1 {
        // (full size: the opcodes work on the whole demosaiced area, then the default crop)
        let whole = noted(spec, product::read(&spec.product, &spec.key, 1))?;
        // (no memory for a warp: no twin; the plain development, which reports it, is what the caller falls back on)
        raw.finish_demosaiced(whole).ok()
    } else {
        // Binned (`OpcodeList3` operations that scale to a block, gain maps and tables, are binned with the mosaic): the
        // plain development bins the whole area, applies the list at the binned scale, then crops there. The same here,
        // from the product's block means of the whole area.
        let whole = Window { x: 0, y: 0, width: a.width, height: a.height };
        let binned = noted(spec, product::read_window(&spec.product, &spec.key, Some(whole), factor, None))?;
        raw.finish_binned_demosaiced(binned, factor)
    }
}

/// Whether a raw's full-size demosaic may go to the GPU (issue #1377): unless `<PREFIX>_GPU_DEMOSAIC=0`. The GPU's own
/// switches (the preference, `<PREFIX>_GPU=0`) apply too, and without a GPU the CPU does it.
fn gpu_demosaic() -> bool {
    std::env::var(lcc_brand::env_var("GPU_DEMOSAIC")).map_or(true, |v| v.trim() != "0")
}

/// Loads that fitted a kept photo tone beside the development (`load_bytes_now`, tests).
#[cfg(test)]
pub(crate) static TONE_BESIDE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Tests: fit the kept photo tone before the development, as before CULL-SPEED-TONE-BESIDE.
#[cfg(test)]
pub(crate) static TONE_BESIDE_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
fn tone_beside_off() -> bool {
    TONE_BESIDE_OFF.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(test))]
fn tone_beside_off() -> bool {
    false
}

fn load_bytes_now(
    bytes: std::borrow::Cow<'_, [u8]>,
    max_edge: usize,
    denoise: Option<&DenoiseSpec>,
    options: LoadOptions,
    allow_reduced: bool,
) -> Result<(Rgb32f, Option<Rgb32f>, SourceInfo, bool), String> {
    if lcc_raw::probe(&bytes).is_some() {
        // a thumbnail (`allow_reduced`, never an export) of a DNG that keeps smaller copies of its raw image
        // (Lightroom's merges) develops the smallest that covers it, and a C-RAW CR3 only its coarsest wavelet levels
        // (when its camera reads with lcc-raw); a denoised photo's twin needs the full mosaic
        let reduced = (allow_reduced && denoise.is_none() && max_edge < usize::MAX && reduced_matches_full(&bytes))
            .then(|| lcc_raw::decode_reduced(&bytes, max_edge).ok().flatten())
            .flatten();
        let used_reduced = reduced.is_some();
        let t_decode = web_time::Instant::now();
        let decoded = match reduced {
            Some(r) => Ok(r),
            None => decode_raw_at(&bytes, options.process),
        };
        let mut raw = match decoded.map_err(|e| preview_reason(&bytes, e)) {
            Ok(r) => r,
            Err(Ok(why)) => {
                // show the camera's embedded JPEG (rendered, not raw) until the variant is supported
                return load_embedded_preview(&bytes, max_edge)
                    .map(|(img, info)| (img, None, info, false))
                    .ok_or(format!("unsupported raw ({why}) without an embedded preview"));
            }
            Err(Err(e)) => return Err(e),
        };
        let decode_ms = t_decode.elapsed().as_secs_f64() * 1e3;
        lcc_pipeline::meter::add("raw decode", t_decode.elapsed());
        // hot, dead and stuck pixels are corrected on the mosaic, before anything reads it
        // (a reduced mosaic, a CR3's coarsest wavelet levels, has averaged them away, and its pixels must not be
        // learned into the body's sensor map)
        let pixel_options = RawOptions::of(&options);
        let pixel_options = RawOptions { pixel_fix: pixel_options.pixel_fix && !used_reduced, ..pixel_options };
        let pixels = repair_decoded(&mut raw, &bytes, &pixel_options, options.outliers);
        // linear data stored below the camera's scale: how much of the baseline exposure only restores it (read from the
        // file's own tags, before a profile replaces them)
        let data_scale = 2f32.powf(lcc_raw::color::data_scale_ev(&raw) as f32);
        // the photo's camera profile (`.dcp`), or its camera's default one, replaces the file's colour model
        // (its own look, tone curve and look table, only "As profile": under one of the app's looks its calibration only).
        // A profile without a tone curve of its own (most chart-made ones) keeps the tone the photo has without it,
        // fitted below with the file's own colour (`own_colour`), whichever look sits on top.
        let own_colour = crate::camera_profiles::profile_for_at(&raw.color, &raw.metadata, &options.camera, options.process)
            .filter(|d| crate::camera_preview::keeps_photo_tone(d))
            .map(|_| raw.color.clone());
        let dcp =
            crate::camera_profiles::apply_choice_with(&mut raw.color, &raw.metadata, &options.camera, options.camera_look, options.process).is_some();
        // Embedded lens corrections are applied by the pipeline ("Enable Profile Corrections"), not baked in
        // (removed before the camera look's binned sensor proxy too, which needs an empty `OpcodeList3`).
        let info = raw.info();
        let window = lcc_raw::sensor_window(&bytes, [info.active_area.width, info.active_area.height]);
        // a flat-field map works in full-resolution sensor pixels: a reduced DNG copy has a smaller active area
        // of its own, so the full image's comes from the file's header
        let full_active = if used_reduced {
            lcc_raw::probe_info(&bytes).ok().map(|i| [i.active_area.width, i.active_area.height])
        } else {
            Some([info.active_area.width, info.active_area.height])
        };
        let full_window = if used_reduced { full_active.and_then(|a| lcc_raw::sensor_window(&bytes, a)) } else { window };
        let (lens, lens_from_file) = match crate::lens_profiles::resolve_raw(&info, window, || lcc_meta::extract(&bytes), None) {
            Some((l, applied)) => (
                Some(match full_active {
                    Some(active) => off_for_a_smaller_area(l, &bytes, active),
                    None => l,
                }),
                applied == crate::lens_profiles::Applied::Embedded,
            ),
            None => (None, false),
        };
        // (the camera look still pairs the sensor with the camera JPEG through the warp the camera applied to it)
        let lens_geometry = crate::camera_preview::lens_geometry(&raw.opcodes.list3);
        // A DNG's preview already has its lens opcodes applied. Keep them for its single tone fit,
        // then remove them again: the rendered source leaves those corrections to the pipeline.
        let dng_lens_ops =
            (raw.format == lcc_raw::RawFormat::Dng && raw.opcodes.list3.iter().any(|op| op.is_lens_correction())).then(|| raw.opcodes.list3.clone());
        raw.opcodes.list3.retain(|op| !op.is_lens_correction());
        // Which scale white balance is edited on, and the as-shot white on it, from the file's own colour tags or
        // the camera's measured matrices (`Photo::relative_wb` decides the same from the catalog's camera)
        let scale = WbScaleOf::new(raw.format, &raw.color, raw.wb_multipliers, &raw.metadata);
        // (whether the photo's Profile option can start from measured colour: decided before the colour is chosen)
        let colorimetric = crate::camera_preview::colorimetric_camera(&raw).is_some();
        // (a linear DNG that takes its camera's profile can start from its own matrices instead)
        let linear_profiled =
            !dcp && raw.linear_dng_color().is_some_and(|c| crate::camera_preview::linear_dng_profile(c, raw.metadata.model.as_deref()).is_some());
        // (a DNG of rendered RGB: no camera profile describes it, so the Profiles panel offers none)
        let rendered_rgb = lcc_raw::color::is_rendered_rgb(&raw.color);
        // The tone a profile without a curve of its own keeps (`own_colour`) is fitted to the camera JPEG (~0.3 s on a
        // 45 MP raw). Only `camera_tone` reads it, not the development below, so it is fitted beside the development,
        // on a copy of the mosaic as it is now (CULL-SPEED-TONE-BESIDE). The fit and the starting colour leave each
        // other's results as they are in either order (they only set the camera database's level overrides, the same
        // values each time, and put the colour tags back). A DNG whose lens opcodes are put back for the fit keeps the
        // fit before the starting colour.
        let tone_beside = own_colour.is_some() && dng_lens_ops.is_none() && !tone_beside_off();
        let (own_beside, own_colour) = if tone_beside { (own_colour, None) } else { (None, own_colour) };
        let mut fit_copy = own_beside.as_ref().map(|_| raw.clone());
        let t_colour = web_time::Instant::now();
        // the source's segmentation mattes (DNG semantic masks), read while the starting colour is fitted
        let (((xy, t, camera_look), kept_tone), mattes) = rayon::join(
            // (the fit of the photo's process: V1 to V9 keep theirs, `camera_preview::FitGen`)
            || {
                crate::camera_preview::with_fit_gen(crate::camera_preview::FitGen::of_process(options.process), || {
                    let removed = dng_lens_ops.map(|ops| std::mem::replace(&mut raw.opcodes.list3, ops));
                    // With the opcodes restored, the proxy already includes vignetting; do not apply it twice.
                    let embedded = if removed.is_some() { None } else { lens.as_ref() };
                    let kept_tone = own_colour.and_then(|own| {
                        let mut trace = crate::camera_preview::StartTrace::default();
                        crate::camera_preview::tone_without_profile(
                            &mut raw,
                            own,
                            &bytes,
                            lens_geometry.as_ref(),
                            embedded,
                            // (Calibrated camera colour is a choice for a photo without a camera profile)
                            lcc_develop::CameraColour::Auto,
                            &mut trace,
                        )
                    });
                    let colour = crate::camera_preview::starting_colour(&mut raw, &bytes, lens_geometry.as_ref(), embedded, options.colour, dcp);
                    if let Some(ops) = removed {
                        raw.opcodes.list3 = ops;
                    }
                    (colour, kept_tone)
                })
            },
            || dng_mattes(&bytes, &info),
        );
        // (which merge a file of linear RGB is, for its noise below: from the file alone, never from the edit; read here, while
        // the file's bytes are still at hand)
        let merge = if options.linear_noise && !used_reduced { lcc_raw::linear_source::linear_source(&bytes) } else { None };
        lcc_pipeline::meter::add("raw starting colour", t_colour.elapsed());
        if lcc_pipeline::profiling() {
            eprintln!(
                "[profile] raw load: decode {decode_ms:.1} ms, repair + outliers + profile {:.1} ms, starting colour {:.1} ms",
                (t_colour - t_decode).as_secs_f64() * 1e3 - decode_ms,
                t_colour.elapsed().as_secs_f64() * 1e3
            );
        }
        // Previews and thumbnails bin the mosaic straight to (about) the size they need; only
        // larger levels (exports, 1:1) demosaic the whole sensor.
        // (the binning or demosaic, the denoised twin and the sensor's noise read the mosaic; the kept tone's fit runs
        // beside them on its own copy of it)
        let t0 = web_time::Instant::now();
        // (the demosaic below and the sensor-noise model's `Develop::Demosaic` after it both read this one choice)
        let method = demosaic_method_for(max_edge, options.ahd_blend);
        let develop_mosaic = || -> Result<_, String> {
            let bin = if options.keep_binned { export_bin_factor(&raw, max_edge) } else { bin_factor(&raw, max_edge) };
            // (binned: block means, and which colours had a clipped sample in each block)
            let binned = match bin {
                // process V17 (`rebuild_of`): the colour planes on the block centres, as a full-size render has them
                Some(k) if options.highlight_headroom => raw.develop_binned_masked_aligned(k, HIGHLIGHT_CLIP).map_err(|e| e.to_string())?,
                Some(k) => raw.develop_binned_masked(k, HIGHLIGHT_CLIP).map_err(|e| e.to_string())?,
                None => None,
            };
            let factor = if binned.is_some() { bin.unwrap_or(1) } else { 1 };
            let (img, clip_mask) = match binned {
                Some((img, mask)) => (img, Some(mask)),
                None => {
                    let img = match method {
                        lcc_raw::Method::Ahd if gpu_demosaic() => raw.develop_ahd_with(lcc_gpu::demosaic_ahd),
                        m => raw.develop(m),
                    };
                    (img.map_err(|e| e.to_string())?, None)
                }
            };
            // the same development from the denoised mosaic, when the photo has been denoised
            let twin = denoise.and_then(|spec| denoised_camera_rgb(&raw, spec, factor)).filter(|d| d.width == img.width && d.height == img.height);
            // The sensor's noise for the colour NR of process V14 on (`lcc_pipeline::sensor_noise`), read off the repaired
            // mosaic before its samples go: a Bayer mosaic developed whole (not a reduced copy), with no opcode list or pixel
            // aspect that changes the samples after the development. The catalog's measurement of the file, when it has
            // one, instead of measuring again.
            let t_noise = web_time::Instant::now();
            let noise_ab: Option<(f32, f32)> = (options.sensor_noise
                && !used_reduced
                && raw.cfa.as_ref().is_some_and(|c| c.is_bayer())
                && raw.opcodes.list3.is_empty()
                && (raw.pixel_aspect - 1.0).abs() < 1e-9)
                .then(|| match options.known_noise {
                    Some([a, b]) => Some((f32::from_bits(a), f32::from_bits(b))),
                    None => raw.normalized_sampler().map(|at| {
                        let a = raw.active_area;
                        lcc_denoise_core::builtin::estimate_noise_by(a.width, a.height, &lcc_denoise_core::builtin::NoiseProbe::default(), at)
                    }),
                })
                .flatten()
                .filter(|&(a, b)| lcc_pipeline::sensor_noise::SensorNoise::new(a, b).is_some());
            if lcc_pipeline::profiling() && options.sensor_noise {
                eprintln!("[profile] raw sensor noise: {:.1} ms ({noise_ab:?})", t_noise.elapsed().as_secs_f64() * 1e3);
            }
            // The noise of a merge, for the colour NR of process V16 on: measured on its stored full-size samples, whatever size
            // was developed, which have no lens correction applied. Under the same conditions as the mosaic's, and for this decode
            // only.
            let t_noise = web_time::Instant::now();
            let merge_noise =
                merge.filter(|_| raw.opcodes.list3.is_empty() && (raw.pixel_aspect - 1.0).abs() < 1e-9).and_then(|m| merge_noise(&raw, m, t.wb));
            if lcc_pipeline::profiling() && merge.is_some() {
                eprintln!("[profile] merge noise: {:.1} ms ({merge:?}, {merge_noise:?})", t_noise.elapsed().as_secs_f64() * 1e3);
            }
            Ok((img, clip_mask, factor, twin, noise_ab, merge_noise))
        };
        let fit_kept_tone = || {
            let (own, copy) = (own_beside?, fit_copy.as_mut()?);
            let t = web_time::Instant::now();
            let mut trace = crate::camera_preview::StartTrace::default();
            // (the photo's process's fit, as the starting colour beside it: `with_fit_gen` is per thread)
            let tone = crate::camera_preview::with_fit_gen(crate::camera_preview::FitGen::of_process(options.process), || {
                // (Auto, as in the fit before the starting colour)
                let auto = lcc_develop::CameraColour::Auto;
                crate::camera_preview::tone_without_profile(copy, own, &bytes, lens_geometry.as_ref(), lens.as_ref(), auto, &mut trace)
            });
            if lcc_pipeline::profiling() {
                eprintln!("[profile] kept photo tone fitted beside the development in {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
            }
            tone
        };
        let (developed, kept_beside) = if tone_beside {
            #[cfg(test)]
            TONE_BESIDE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            rayon::join(develop_mosaic, fit_kept_tone)
        } else {
            (develop_mosaic(), None)
        };
        drop(fit_copy);
        drop(bytes);
        let (img, clip_mask, factor, twin, noise_ab, merge_noise) = developed?;
        let kept_tone = kept_tone.or(kept_beside);
        let develop = match clip_mask.as_ref() {
            Some(_) => lcc_pipeline::sensor_noise::Develop::Binned(factor),
            None => lcc_pipeline::sensor_noise::Develop::Demosaic(method),
        };
        // the samples aren't needed any more (the colour model below reads only the tags)
        let raw_float = matches!(raw.data, lcc_raw::RawData::F32(_));
        let raw_bits = u8::try_from(raw.bits).unwrap_or(16);
        raw.data = lcc_raw::RawData::U16(Vec::new());
        let hue_sat = camera_look.as_ref().and_then(|p| p.hue_sat.as_ref()).and_then(crate::camera_preview::HueSat::new);
        // A DNG's own profile look (hue/saturation map, look table), DNG spec chapter 6.
        let tables = lcc_raw::profile::ProfileTables::new(&raw.color.profile, lcc_raw::color::illuminant_weight(&raw.color, xy));
        // White balance re-evaluates the file's own colour model (when it has one and no file-local look matrix sits
        // on top of it). A model's measured matrices never do: they only give the Kelvin scale its numbers, and the
        // picture is adapted from the as-shot white as every fitted look is (so settings from before that scale
        // existed render exactly as they did, `lcc_pipeline::local::legacy_white`).
        // (a DNG's fitted tone leaves its colour model alone; a linear DNG's camera profile replaces it)
        let own_model = raw.format == lcc_raw::RawFormat::Dng
            && camera_look.as_ref().is_some_and(|l| l.hue_sat.is_none() && l.matrix == lcc_color::Mat3::IDENTITY);
        let has_model = scale.own_matrix && !t.matrix_is_fallback && (camera_look.is_none() || own_model || dcp);
        // Process V17: the tables wait for the white balance (DNG spec ch. 6 order), which the pipeline applies after
        // re-balancing to the chosen white; only with the camera's own model (the white balance re-develops through
        // it) and no fitted look's hue/saturation step after them
        let defer = options.defer_tables && has_model && tables.is_some() && hue_sat.is_none();
        let gain = 2f32.powf(t.baseline_exposure as f32);
        let colour = CameraColourModel {
            wb: t.wb,
            matrix: camera_look.as_ref().map(|p| p.matrix.mul(&t.matrix)).unwrap_or(t.matrix),
            gain,
            tables: if defer { None } else { tables.as_ref() },
            hue_sat: hue_sat.as_ref(),
        };
        // What a white-balanced neutral pixel at the sensor's white (1, 1, 1 after the multipliers) reads as luminance
        // once the colour model has run (the matrix's neutral row sums, its fitted look's gain, the baseline exposure):
        // the scale a base curve divides the scene value by, so the curve sees sensor white as 1 (`SourceInfo::white_scale`).
        // (data stored below the camera's scale have sensor white that far below 1: the gain that restores it is not
        // divided out, so their curve input is the camera raw's)
        let curve_gain = colour.gain / data_scale;
        let white_scale = {
            let m = colour.matrix.to_f32();
            let neutral = [m[0].iter().sum::<f32>(), m[1].iter().sum::<f32>(), m[2].iter().sum::<f32>()];
            let y = lcc_color::luminance_2020(neutral) * curve_gain;
            if y.is_finite() && y > 0.0 { y } else { 1.0 }
        };
        // the raw green a developed pixel stands for: the green row of the inverse of gain · matrix · multipliers
        // (`SourceInfo::green_probe`)
        let green_probe = {
            let dev = colour.matrix.mul(&lcc_color::Mat3::diag(f64::from(colour.wb[0]), f64::from(colour.wb[1]), f64::from(colour.wb[2])));
            dev.inverse().map(|i| i.0[1].map(|v| v as f32 / curve_gain)).filter(|p| p.iter().all(|v| v.is_finite()))
        };
        // camera RGB → what the pipeline takes: clipped highlights rebuilt, white balance and the colour model applied,
        // fitted to `max_edge` and upright (the same for the plain and the denoised picture)
        let finish = |mut img: Rgb32f| {
            let mut stages = vec![("develop", t0.elapsed())];
            stages.push(("transform", t0.elapsed()));
            // process V17 (the Rebuild method): Lightroom Classic's colour near the clip, with the clipped highlights rebuilt to
            // meet it; the photo's other methods (and every earlier process) are read by `rebuild_highlights_with`
            let v17_rebuild = options.highlight_headroom && options.highlight == lcc_raw::highlight::Mode::Rebuild;
            let near = v17_rebuild.then(|| NearClip::new(colour.wb, &colour.matrix)).flatten();
            match (&near, &clip_mask) {
                (Some(nc), mask) => colour.rebuild_highlights_near_clip(&mut img, mask.as_deref(), rebuild_of(&options), nc),
                (None, Some(mask)) if v17_rebuild => colour.rebuild_highlights_masked(&mut img, mask, rebuild_of(&options)),
                (None, None) if v17_rebuild => colour.rebuild_highlights(&mut img, rebuild_of(&options)),
                _ => colour.rebuild_highlights_with(&mut img, options.highlight, clip_mask.as_deref()),
            }
            stages.push(("highlights", t0.elapsed()));
            colour.apply(&mut img);
            stages.push(("colour", t0.elapsed()));
            // a full-size render keeps the picture (fitting it to its own size would copy it, ~390 MB at 33 MP)
            // (an export's binned source keeps its size: the pipeline takes it to the output in one Lanczos step)
            let img = if !options.keep_binned && img.width.max(img.height) > max_edge { fit(&img, max_edge, max_edge, Filter::Box) } else { img };
            stages.push(("fit", t0.elapsed()));
            let img = img.into_oriented(raw.orientation);
            stages.push(("orient", t0.elapsed()));
            (img, stages)
        };
        let developed = (img.width, img.height);
        let (img, stages) = finish(img);
        // the noise model's description of this development (the fit's resize and the orientation after it)
        let decoded_by = || {
            let gain = colour.gain;
            let matrix = colour.matrix.to_f32().map(|row| row.map(|v| v * gain));
            let fitted = if raw.orientation.swaps_axes() { (img.height, img.width) } else { (img.width, img.height) };
            let mut steps = Vec::new();
            if fitted != developed {
                steps.push(lcc_pipeline::sensor_noise::Resample::Resize { from: developed, to: fitted, filter: Filter::Box });
            }
            if raw.orientation != lcc_raw::Orientation::Normal {
                steps.push(lcc_pipeline::sensor_noise::Resample::Orient(raw.orientation));
            }
            (matrix, steps)
        };
        let sensor_noise = noise_ab.map(|(a, b)| {
            let (matrix, steps) = decoded_by();
            let n = lcc_pipeline::sensor_noise::SourceNoise { a, b, develop, multipliers: colour.wb, matrix, steps };
            // (a demosaic's response for these multipliers, worked out here, not in a render)
            n.prepare();
            Arc::new(n)
        });
        let linear_noise = merge_noise.map(|noise| {
            let (matrix, steps) = decoded_by();
            Arc::new(lcc_pipeline::sensor_noise::LinearSourceNoise { noise, binned: factor, multipliers: colour.wb, matrix, steps })
        });
        if lcc_pipeline::meter::on() {
            // (`develop` is the binning or the demosaic, the rest the colour finish of the camera RGB)
            let mut prev = std::time::Duration::ZERO;
            for (n, t) in &stages {
                let stage = if *n == "develop" { if factor > 1 { "raw binning" } else { "raw demosaic" } } else { "raw finish" };
                lcc_pipeline::meter::add(stage, t.saturating_sub(prev));
                prev = *t;
            }
        }
        if lcc_pipeline::profiling() {
            let mut prev = std::time::Duration::ZERO;
            let parts: Vec<String> = stages
                .iter()
                .map(|(n, t)| {
                    let d = *t - prev;
                    prev = *t;
                    format!("{n} {:.1}", d.as_secs_f64() * 1e3)
                })
                .collect();
            eprintln!("[profile] raw source {}×{} (max {max_edge}, ms after decode): {}", img.width, img.height, parts.join(", "));
        }
        let twin = twin.map(|picture| finish(picture).0);
        // White balance re-evaluates the file's own colour model (when it has one and no file-local look matrix sits
        // on top of it). A model's measured matrices never do: they only give the Kelvin scale its numbers, and the
        // picture is adapted from the as-shot white as every fitted look is (so settings from before that scale
        // existed render exactly as they did, `lcc_pipeline::local::legacy_white`).
        // (one whose preview gave it its tone is on its own matrices already)
        let colorimetric = colorimetric || (linear_profiled && !own_model);
        let camera_color = has_model.then(|| {
            // the tags without their profile look (applied while decoding), or with its tables when they wait for the
            // white balance (the tone curve and gain table map have stages of their own: `camera_tone`, `local_tone`)
            let profile = if defer {
                lcc_raw::profile::ProfileLook {
                    hue_sat_map: raw.color.profile.hue_sat_map.clone(),
                    look_table: raw.color.profile.look_table.clone(),
                    ..Default::default()
                }
            } else {
                Default::default()
            };
            let tags = lcc_raw::ColorData { profile, ..raw.color.clone() };
            Arc::new(lcc_pipeline::CameraColor { tags, developed_for: xy, deferred_tables_gain: defer.then_some(gain) })
        });
        // a fitted look's tone, else the tone a profile without a curve of its own keeps, else the file's (or profile's) curve
        // (the tone kept under a profile without a curve is marked: process 9 draws it in Lightroom's default look)
        let camera_tone = camera_look
            .as_ref()
            .map(|p| p.tone)
            .or(kept_tone.map(lcc_pipeline::tone::CameraTone::under_default_curve))
            .or_else(|| raw.color.profile.tone_curve.as_ref().and_then(dng_tone_curve));
        if lcc_pipeline::profiling() {
            let from = if camera_look.is_some() {
                "fitted look"
            } else if kept_tone.is_some() {
                "kept photo tone"
            } else if camera_tone.is_some() {
                "profile curve"
            } else {
                "none"
            };
            eprintln!("[profile] camera tone: {from}");
        }
        let placement = source_placement(&raw, full_active, full_window);
        let local_tone = local_tone(&raw, lcc_raw::gaintable::SourcePlacement::new(placement.rect, placement.orientation));
        let (temp, tint) = scale.as_shot(xy);
        return Ok((
            img,
            twin,
            SourceInfo {
                raw: true,
                as_shot_temp: temp,
                as_shot_tint: tint,
                lens,
                lens_from_file,
                relative_wb: scale.relative,
                legacy_relative_wb: scale.legacy_relative,
                camera_color,
                camera_tone,
                white_scale: Some(white_scale),
                green_probe,
                mattes,
                local_tone,
                filters: None,
                // (the catalog knows the original's size: `media::source_info`)
                native_long: None,
                colorimetric,
                rendered_rgb,
                alpha: None,
                infrared: None,
                generated: None,
                avoid: None,
                pixels: Some(pixels),
                // (the catalog knows which photo this is: `media::source_info`)
                identity: None,
                // (the session adds it: `media::Media::analysis_source`)
                analysis: None,
                placement: Some(placement),
                // (the session adds the catalog's maps: `media`, as it adds the generated patches)
                vignetting_maps: None,
                space_origin: Some("raw".into()),
                bits_per_sample: Some(raw_bits),
                float: raw_float,
                sensor_noise,
                linear_noise,
            },
            used_reduced,
        ));
    }
    let d = lcc_codecs::decode(&bytes, fit_box(max_edge)).map_err(|e| e.to_string())?;
    drop(bytes);
    let space_origin = Some(d.space.origin.as_str().to_string());
    let bits_per_sample = Some(d.bit_depth);
    let float = d.float;
    // the denoised picture of a finished picture, brought to this decode's size and through the same conversion
    let twin = denoise.and_then(|spec| denoised_finished(&d, spec));
    let img = d.to_working();
    let orientation = Orientation::from_exif(d.orientation);
    // the transparency, fitted and oriented with the pixels, for exports that keep it (issue #2976);
    // a channel that is opaque everywhere is not kept (a decoder's fit brings 1.0 back as 0.99999994:
    // that is not transparency, and the photo must render as an opaque one)
    const OPAQUE: f32 = 1.0 - 1e-4;
    let alpha = d.alpha.filter(|a| (a.width, a.height) == (img.width, img.height) && a.data.iter().any(|&v| v < OPAQUE)).map(|a| {
        let a = if a.width.max(a.height) > max_edge { fit(&a, max_edge, max_edge, Filter::Mitchell) } else { a };
        Arc::new(a.into_oriented(orientation))
    });
    // a film scanner's infrared pass, fitted and oriented with the pixels (Find Film Dust reads it)
    let infrared = d.infrared.filter(|p| (p.width, p.height) == (img.width, img.height)).map(|p| {
        let p = if p.width.max(p.height) > max_edge { fit(&p, max_edge, max_edge, Filter::Mitchell) } else { p };
        Arc::new(p.into_oriented(orientation))
    });
    let finish = |img: Rgb32f| {
        let img = if img.width.max(img.height) > max_edge { fit(&img, max_edge, max_edge, Filter::Mitchell) } else { img };
        img.into_oriented(orientation)
    };
    let img = finish(img);
    let twin = twin.map(finish).filter(|t| t.width == img.width && t.height == img.height);
    Ok((img, twin, SourceInfo { alpha, infrared, space_origin, bits_per_sample, float, ..SourceInfo::default() }, false))
}

/// The cached denoised picture of a finished picture (gamma-encoded sRGB at the file's full size, see
/// `crate::denoise`), at the size of `d` (a reduced decode is matched by binning and resampling) and in the working
/// space, as [`lcc_codecs::Decoded::to_working`] has `d`. `None` when the product is missing, damaged, made from
/// something else or not the shape of this picture.
fn denoised_finished(d: &lcc_codecs::Decoded, spec: &DenoiseSpec) -> Option<Rgb32f> {
    use lcc_denoise::product;
    let header = product::read_header_at(&spec.product).ok()?;
    let (w, h) = (d.image.width, d.image.height);
    if header.key != spec.key || w == 0 || h == 0 || header.width < w || header.height < h {
        return None;
    }
    // the same picture: the aspect ratios agree to within the rounding of a reduced decode
    let (fw, fh) = (header.width as f64 / w as f64, header.height as f64 / h as f64);
    if (fw - fh).abs() > 0.02 * fw.max(fh) + 2.0 / (w.min(h) as f64) {
        return None;
    }
    let factor = (header.width / w).min(header.height / h).max(1);
    let encoded = noted(spec, product::read(&spec.product, &spec.key, factor))?;
    let encoded = if (encoded.width, encoded.height) == (w, h) { encoded } else { lcc_raster::resample::resize(&encoded, w, h, Filter::Mitchell) };
    let linear = encoded.map(|p| p.map(lcc_color::transfer::srgb_to_linear));
    let m = lcc_codecs::SourceSpace::named(lcc_codecs::NamedSpace::Srgb, lcc_codecs::SpaceOrigin::Untagged).to_working().to_f32();
    Some(linear.map(|p| {
        [
            m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2],
            m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2],
            m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2],
        ]
    }))
}

/// Which white-balance scale a raw is edited on, decided from the file alone, the way the catalog decides it from
/// the photo's format and camera (`lcc_catalog::relative_wb_camera`; a test keeps the two in step).
///
/// A file with colour matrices of its own (DNG) has an absolute scale from its tags. A file without
/// (`camera_preview::file_local_look`) has one when its camera's matrices are measured
/// (`lcc_raw::spectral`), else when its camera's white-balance presets give one
/// (`lcc_raw::kelvin_presets`), else when the camera database has matrices for it (`lcc_camdb`, dcraw's table):
/// each turns its as-shot multipliers into Kelvin and tint, nothing else — the
/// look stays the file's fit. Any other raw is edited relative to its as-shot look (6500 K / 0 means as shot).
pub(crate) struct WbScaleOf {
    own_matrix: bool,
    pub(crate) relative: bool,
    /// Kelvin through the camera's measured matrices or presets: edited on the relative scale before those were used.
    legacy_relative: bool,
    /// The as-shot white through the measured matrices or the presets, when that is where the scale comes from.
    scale_white: Option<lcc_color::Xy>,
    /// The camera's measured matrices, when they give the scale.
    camera: Option<&'static lcc_raw::spectral::Camera>,
    /// The camera database entry whose matrices give the scale, when neither the spectral table nor presets do.
    db: Option<lcc_camdb::Entry>,
}

/// The white balance a DNG of a raw's camera RGB (Photo Merge) declares so that it shows as its source does
/// ([`WbScaleOf::dng_white`]).
pub(crate) enum DngWhite {
    /// Colour tags with the camera's measured matrices: the DNG reads every white through them, as the source does.
    Matrices(Box<lcc_raw::ColorData>),
    /// The white the source's scale shows at As Shot.
    At(lcc_color::Xy),
}

impl WbScaleOf {
    pub(crate) fn new(format: lcc_raw::RawFormat, color: &lcc_raw::ColorData, wb_multipliers: Option<[f32; 3]>, meta: &lcc_meta::Metadata) -> Self {
        let own_matrix = lcc_raw::color::has_matrix(color);
        let fitted = crate::camera_preview::file_local_look(format) && !own_matrix;
        let model = meta.model.as_deref().filter(|_| fitted);
        let camera = model.and_then(|model| lcc_raw::spectral::find(meta.make.as_deref(), model));
        let presets = camera.is_none() && model.is_some_and(|model| lcc_raw::kelvin_presets::covers(meta.make.as_deref(), model));
        // data the camera balanced already (unit multipliers) read As Shot from the levels it balanced them with
        let shot = color.balanced_as_shot.or(wb_multipliers);
        let scale_white = match camera {
            Some(c) => lcc_raw::spectral::as_shot_white_through(c, color, shot),
            None if presets => lcc_raw::kelvin_presets::as_shot_white(color, shot),
            None => None,
        };
        // else the camera database's matrices (dcraw's table, …), the last way to a Kelvin reading
        let db = (camera.is_none() && !presets)
            .then(|| model.and_then(|model| lcc_camdb::find(meta.make.as_deref(), model)))
            .flatten()
            .filter(|e| lcc_raw::color::has_matrix(&e.color_data()));
        let scale_white = scale_white.or_else(|| db.as_ref().and_then(|e| e.as_shot_white_through(color, shot)));
        let covered = camera.is_some() || presets || db.is_some();
        WbScaleOf { own_matrix, relative: fitted && !covered, legacy_relative: fitted && covered, scale_white, camera, db }
    }

    /// What a DNG of this raw's camera RGB declares so that it shows the white balance as this scale does: the
    /// camera's measured matrices when they give the scale, else the white the scale shows at As Shot (the presets'
    /// reading; 6500 K / 0 on the relative scale; else `own`, the white the file's tags give).
    pub(crate) fn dng_white(&self, color: &lcc_raw::ColorData, own: lcc_color::Xy) -> DngWhite {
        if let Some(camera) = self.camera {
            let mut c = lcc_raw::ColorData { profile: Default::default(), kelvin_presets: None, ..color.clone() };
            if camera.fill(&mut c) {
                return DngWhite::Matrices(Box::new(c));
            }
        }
        if let Some(e) = &self.db {
            let mut c = lcc_raw::ColorData { profile: Default::default(), kelvin_presets: None, ..color.clone() };
            if e.fill(&mut c) {
                return DngWhite::Matrices(Box::new(c));
            }
        }
        if self.relative {
            return DngWhite::At(lcc_color::cct::temp_tint_to_xy(6500.0, 0.0));
        }
        DngWhite::At(self.scale_white.unwrap_or(own))
    }
    /// The as-shot temperature and tint on the file's scale: the relative scale's reference, the white through
    /// the measured matrices or the presets, else `own` (the white the file's own tags give). Whole numbers, as the
    /// catalog keeps them. A covered camera whose file names no white (no multipliers, or no presets) falls back to
    /// `own`, D65.
    fn as_shot(&self, own: lcc_color::Xy) -> (f64, f64) {
        if self.relative {
            return (6500.0, 0.0);
        }
        let (t, tint) = xy_to_temp_tint(self.scale_white.unwrap_or(own));
        (t.round(), tint.round())
    }
}

/// The raw's gain table map with where its developed picture (the default crop, oriented) sits in
/// the active area: rendered when the photo's "Camera local tone mapping" option is on.
fn local_tone(raw: &lcc_raw::RawImage, placement: lcc_raw::gaintable::SourcePlacement) -> Option<Arc<lcc_pipeline::local_tone::LocalTone>> {
    let map = raw.color.profile.gain_table_map.clone()?;
    Some(Arc::new(lcc_pipeline::local_tone::LocalTone { map, placement }))
}

/// Where a raw's developed picture (the default crop, oriented) sits in its active area, and that area on the sensor:
/// for the gain table ([`local_tone`]) and a flat-field map (`lcc_pipeline::vignetting_calibration`). `full_active` is the
/// full-resolution active area's size (a reduced DNG copy has a smaller one of its own; `None` when unknown) and
/// `window` where it sits on the sensor (`lcc_raw::sensor_window`).
fn source_placement(
    raw: &lcc_raw::RawImage,
    full_active: Option<[usize; 2]>,
    window: Option<lcc_raw::SensorWindow>,
) -> lcc_raw::gaintable::SourcePlacement {
    placement_from(raw.active_area, raw.crop, raw.orientation, full_active, window)
}

/// [`source_placement`] from the parts of a raw's facts it reads (the decode's and a header read's alike).
pub(crate) fn placement_from(
    a: lcc_raw::Rect,
    crop: lcc_raw::Rect,
    orientation: lcc_geom::Orientation,
    full_active: Option<[usize; 2]>,
    window: Option<lcc_raw::SensorWindow>,
) -> lcc_raw::gaintable::SourcePlacement {
    let (aw, ah) = (a.width.max(1) as f64, a.height.max(1) as f64);
    // (the default crop within the active area, the whole area without one: `RawImage::develop_crop`)
    let c = crop.default_crop(a.width, a.height, 1);
    let rect = [c.x as f64 / aw, c.y as f64 / ah, c.width as f64 / aw, c.height as f64 / ah];
    let window = window.filter(|w| Some(w.size) == full_active);
    lcc_raw::gaintable::SourcePlacement { active_size: full_active, window, ..lcc_raw::gaintable::SourcePlacement::new(rect, orientation) }
}

/// Where a raw file's developed picture sits on its sensor, from its header (no decode): what a flat-field map is
/// matched against before the photo is rendered. `None`: not a raw this build reads.
pub fn placement_of(bytes: &[u8]) -> Option<lcc_raw::gaintable::SourcePlacement> {
    lcc_raw::probe(bytes)?;
    let info = lcc_raw::probe_info(bytes).ok()?;
    let active = [info.active_area.width, info.active_area.height];
    let window = lcc_raw::sensor_window(bytes, active);
    Some(placement_from(info.active_area, info.crop, info.orientation, Some(active), window))
}

/// The semantic masks of a DNG that AI masks understand, over the developed image (default crop,
/// oriented like it). Person mattes without a confidently selected pixel are left out (the
/// Subject mask then falls back to its heuristic); a sky matte counts even when empty (no sky).
fn dng_mattes(bytes: &[u8], raw: &lcc_raw::RawInfo) -> Option<Arc<lcc_pipeline::masks::Mattes>> {
    use lcc_pipeline::masks::{MatteKind, Mattes};
    if raw.format != lcc_raw::RawFormat::Dng {
        return None;
    }
    let mut mattes = Mattes::default();
    for m in lcc_raw::semantic_masks(bytes) {
        let Some(kind) = matte_kind(&m.name) else { continue };
        let Some(img) = m.developed(raw.active_area, raw.crop) else { continue };
        if kind != MatteKind::Sky && !img.data.iter().any(|&v| v >= 128) {
            continue;
        }
        mattes.push(kind, img.into_oriented(raw.orientation));
    }
    (!mattes.is_empty()).then(|| Arc::new(mattes))
}

/// What a semantic mask selects, by its `SemanticName`: Apple's (iPhone ProRAW) are named after
/// their auxiliary image types, `urn:com:apple:photo:<year>:aux:<type>`. Other names: `None`.
fn matte_kind(name: &str) -> Option<lcc_pipeline::masks::MatteKind> {
    use lcc_pipeline::masks::MatteKind::*;
    let kind = name.strip_prefix("urn:com:apple:photo:")?.rsplit(':').next()?;
    Some(match kind {
        "semanticskymatte" => Sky,
        "semanticskinmatte" => Skin,
        "semantichairmatte" => Hair,
        "semanticteethmatte" => Teeth,
        "semanticglassesmatte" => Glasses,
        "portraiteffectsmatte" => Person,
        _ => return None,
    })
}

/// A DNG `ProfileToneCurve` (linear in, linear out, 1.0 = white after exposure compensation) as the
/// finish stage's camera tone curve: 32 knots, log-spaced over 12 stops below white; above white
/// the camera tone's shoulder continues it.
pub fn dng_tone_curve(curve: &lcc_raw::profile::ToneCurve) -> Option<lcc_pipeline::tone::CameraTone> {
    let knots: [[f32; 2]; 32] = std::array::from_fn(|i| {
        let x = 2f32.powf(-12.0 + 12.0 * i as f32 / 31.0);
        [x, curve.eval(x).min(0.9995)]
    });
    lcc_pipeline::tone::CameraTone::new(knots)
}

/// Orientation for an embedded preview: its own EXIF orientation when it has one, else the raw file's.
pub(crate) fn preview_orientation(raw_bytes: &[u8], jpeg_orientation: u16) -> Orientation {
    if jpeg_orientation > 1 {
        return Orientation::from_exif(jpeg_orientation);
    }
    lcc_meta::extract(raw_bytes).orientation.unwrap_or(Orientation::Normal)
}

/// What stands in for a raw file we can't decode: its largest embedded JPEG (with `covering`, the smallest one that is
/// at least that big, [`lcc_raw::embedded_preview_covering`]), else, for a TIFF-based raw, the file's own first
/// image when the TIFF reader can show it (a reduced RGB copy: the only preview some containers carry). Returns image
/// bytes for [`lcc_codecs::decode`].
fn stand_in_image(bytes: &[u8], covering: Option<usize>) -> Option<std::borrow::Cow<'_, [u8]>> {
    let jpeg = match covering {
        Some(edge) => lcc_raw::embedded_preview_covering(bytes, u32::try_from(edge).unwrap_or(u32::MAX)),
        None => lcc_raw::embedded_preview(bytes),
    };
    if let Some(jpeg) = jpeg {
        return Some(std::borrow::Cow::Owned(jpeg));
    }
    let undecodable = lcc_raw::probe(bytes).is_some_and(|f| !f.is_supported());
    (undecodable && lcc_codecs::sniff(bytes).is_some_and(|f| f == lcc_codecs::Format::Tiff)).then_some(std::borrow::Cow::Borrowed(bytes))
}

/// Shared colour interpretation for quick previews, unsupported RAW fallback and camera-look fitting (`covering`: see
/// [`stand_in_image`]).
pub(crate) fn decode_raw_preview(bytes: &[u8], opts: lcc_codecs::DecodeOptions, covering: Option<usize>) -> Option<lcc_codecs::Decoded> {
    let jpeg = stand_in_image(bytes, covering)?;
    // the colour space is a property of the JPEG; a TIFF stand-in (the file itself, or a Hasselblad RGB preview
    // wrapped as a TIFF) and a JPEG XL preview are read by their own decoders
    let is_jpeg = jpeg.starts_with(&[0xff, 0xd8]);
    match lcc_raw::embedded_preview_color_space(bytes).filter(|_| is_jpeg) {
        Some(space) => {
            let space = match space {
                lcc_raw::PreviewColorSpace::Srgb => lcc_codecs::NamedSpace::Srgb,
                lcc_raw::PreviewColorSpace::AdobeRgb => lcc_codecs::NamedSpace::AdobeRgb,
            };
            lcc_codecs::decode_jpeg_with_fallback(&jpeg, opts, space).ok()
        }
        None => lcc_codecs::decode(&jpeg, opts).ok(),
    }
}

/// Oriented size of the embedded preview of a raw file.
fn embedded_preview_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let jpeg = stand_in_image(bytes, None)?;
    // headers only, as for other images (issue #367): decoding a full-size preview just for its
    // size took about a second per file in an import; a decode remains the fallback
    let (mut w, mut h, orientation) = match lcc_codecs::read_header(&jpeg) {
        Ok(header) => (header.width, header.height, header.orientation),
        Err(_) => {
            let d = lcc_codecs::decode(&jpeg, lcc_codecs::DecodeOptions::fit(64, 64)).ok()?;
            (d.source_width, d.source_height, d.orientation)
        }
    };
    if preview_orientation(bytes, orientation).swaps_axes() {
        std::mem::swap(&mut w, &mut h);
    }
    Some((w, h))
}

/// The embedded preview of a raw file as a working-space image no larger than `max_edge`, oriented.
pub fn load_embedded_preview(bytes: &[u8], max_edge: usize) -> Option<(Rgb32f, SourceInfo)> {
    // always the largest JPEG: a source's geometry must not depend on its size level (previews match exports)
    let d = decode_raw_preview(bytes, fit_box(max_edge), None)?;
    let img = d.to_working();
    let img = if img.width.max(img.height) > max_edge { fit(&img, max_edge, max_edge, Filter::Mitchell) } else { img };
    let info = SourceInfo {
        space_origin: Some(d.space.origin.as_str().to_string()),
        bits_per_sample: Some(d.bit_depth),
        float: d.float,
        ..SourceInfo::default()
    };
    Some((img.oriented(preview_orientation(bytes, d.orientation)), info))
}

/// The embedded preview of a raw file for display (sRGB, oriented, no larger than `max_edge`): the
/// loupe and grid show it until the raw itself has been developed ([`crate::media::QuickJob`]). The smallest
/// embedded JPEG that covers `max_edge` is decoded, not the largest.
pub fn embedded_preview_srgb(bytes: &[u8], max_edge: usize) -> Option<lcc_raster::Rgba8> {
    let mut d = decode_raw_preview(bytes, fit_box(max_edge), Some(max_edge))?;
    if d.image.width.max(d.image.height) > max_edge {
        d.image = fit(&d.image, max_edge, max_edge, Filter::Box);
        d.alpha = None;
    }
    let o = preview_orientation(bytes, d.orientation);
    Some(d.to_srgb8().oriented(o))
}

/// Decode options fitting into a `max_edge` square; `usize::MAX` (a full-size load) or any edge past
/// `u32::MAX` asks for the largest box rather than wrapping to a small one.
fn fit_box(max_edge: usize) -> lcc_codecs::DecodeOptions {
    let e = u32::try_from(max_edge).unwrap_or(u32::MAX);
    lcc_codecs::DecodeOptions::fit(e, e)
}

/// Filesystem-backed embedded-preview hook (native).
///
/// The quick path reads the file's header and its embedded preview and nothing else (see
/// [`preview_window`]); a container the header cannot point into is planned from its tags
/// (`lcc_raw::sparse::preview_plan`, the same module the import path probes with), and only a
/// file the planner cannot describe falls back to the whole-file path. The memory gate still counts
/// the whole file, which is what the decode of one can hold.
pub fn fs_preview_loader() -> PreviewLoader {
    Arc::new(|path: &str, max_edge: usize| {
        let gate = crate::memory::work_gate();
        let _permit = gate_acquire(gate, gate_len(path).saturating_mul(2));
        // why the quick path declined is worth knowing when a preview is slow or missing: the fall-through to the
        // whole file is designed, so it is a debug line and not an error
        match preview_window(path, max_edge) {
            Ok(Some((header, window, read))) => match quick_image_srgb(&header, &window, read.adobe_rgb, max_edge) {
                Some(image) => return Some(image),
                None => log::debug!("{path}: the quick preview did not decode; reading the whole file"),
            },
            Ok(None) => log::debug!("{path}: no preview the header points at; reading the whole file"),
            Err(e) => log::debug!("quick preview: {e}; reading the whole file"),
        }
        match crate::bounded_read::read_bounded(std::path::Path::new(path), crate::bounded_read::MAX_MEDIA_BYTES) {
            Ok(bytes) => embedded_preview_srgb(&bytes, max_edge),
            Err(e) => {
                log::debug!("{path}: {e}");
                None
            }
        }
    })
}

/// What [`preview_window`] read from a file, so a caller can see what a preview cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewRead {
    pub read: u64,
    /// The file's size.
    pub total: u64,
    /// Whether the preview came from a bounded read (`false`: the whole file was read, which is what
    /// every preview cost before the header path existed).
    pub header_path: bool,
    /// Whether the sparse planner named the ranges, rather than a format's own header fields: the
    /// path a Canon CR3 and the TIFF raws whose preview tag sits past the prefix take (`false` on
    /// the header path, and on the whole-file fallback).
    pub planned: bool,
    /// Adobe RGB when the container says the preview is in it and the JPEG doesn't say otherwise
    /// (`decode_raw_preview` applies the same declaration): the quick decode applies it too.
    pub adobe_rgb: bool,
}

impl PreviewRead {
    /// The share of the file that was read, `0.0`..=`1.0`.
    pub fn fraction(self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        (self.read as f64 / self.total as f64).clamp(0.0, 1.0)
    }
}

/// The file's header and its embedded preview, read without the rest of the file: `(header bytes,
/// preview bytes, what was read)`. `None` when the header points at no preview this build can find,
/// which is the caller's cue to read the file whole. `max_edge` is the size the preview is for: where a file keeps
/// several JPEGs (the plan route), the window is the one [`embedded_preview_srgb`] decodes for that size, the smallest
/// that covers it ([`lcc_raw::embedded_preview_covering`]).
///
/// Why it exists: a 56 MB Fuji RAF keeps its JPEG in the first 5.6 MB (measured: `DSCF9492.RAF`),
/// so reading the file whole to extract it costs ten times the bytes — and on a network share ten
/// times the wait (measured on that file: 2.5 s local against 25.6 s over SMB). `embedded_preview`
/// still needs the whole container, so the header comes back with the window. A preview whose colour
/// space the container declares (Nikon's maker note) is answered by the plan route, which reads it
/// ([`PreviewRead::adobe_rgb`]).
pub fn preview_window(path: &str, max_edge: usize) -> Result<Option<(Vec<u8>, Vec<u8>, PreviewRead)>, String> {
    use std::io::{Read, Seek, SeekFrom};

    // a plain file only: a FIFO named `x.RAF` would wait for a writer, a device would never end
    let (mut file, total) = lcc_readcap::open_read(std::path::Path::new(path), lcc_readcap::Follow::Links).map_err(|e| format!("{path}: {e}"))?;
    let mut prefix = read_prefix(&mut file, path, total)?;

    // What the header itself declares, before the container reader is asked: it clamps a slice to
    // the buffer it was given, so a prefix that stops inside the declared preview yields a
    // self-consistently short range that looks trustworthy (measured on a real 56 MB DSCF9492.RAF:
    // a 4 KiB prefix reports 3948 bytes where the file holds 5.6 MB). Reading the declared extent
    // first costs nothing — it lives in the first bytes of every format covered here.
    if let Some(extent) = raf_preview_extent(&prefix)
        && extent > prefix.len() as u64
    {
        // a header that declares a preview past the cap lies (or is no preview): the whole-file path, itself bounded,
        // takes it from here rather than allocating what the header asks for
        let Some(want) = raf_prefix_len(extent, total) else { return Ok(None) };
        prefix = read_prefix_at(&mut file, path, want, total)?;
    }
    let Some(range) = lcc_raw::bounded_preview(&prefix) else {
        // The header carries no pointer this path reads — a Canon CR3's boxes, a TIFF raw whose
        // preview tag sits past the prefix, the containers whose preview only a scan finds: ask the
        // sparse planner which ranges `embedded_preview` reads before handing the caller the
        // whole-file fallback.
        return planned_preview(&mut file, path, total, max_edge);
    };
    // A preview at the file's end may have been padded past it: clamp rather than fail.
    let end = range.offset.saturating_add(range.window_len).min(total);
    let len = usize::try_from(end.saturating_sub(range.offset)).map_err(|_| format!("{path}: preview too large"))?;
    // When the prefix already covers the range (the usual case: the prefix was grown to the declared
    // extent), take the window out of it. Reading those bytes twice would double a 5.6 MB preview.
    let prefix_len = prefix.len() as u64;
    let from_prefix = usize::try_from(range.offset).ok().and_then(|start| prefix.get(start..start.checked_add(len)?)).map(<[u8]>::to_vec);
    let (window, bytes_read) = match from_prefix {
        Some(window) => (window, prefix_len),
        None => {
            let mut window = vec![0u8; len];
            file.seek(SeekFrom::Start(range.offset)).map_err(|e| format!("{path}: {e}"))?;
            file.read_exact(&mut window).map_err(|e| format!("{path}: {e}"))?;
            (window, prefix_len + len as u64)
        }
    };

    // A lying pointer must not cost the user their preview: hand the caller the whole-file fallback.
    if lcc_raw::embedded_preview_from_range(&window, range).is_none() {
        return Ok(None);
    }
    let read = PreviewRead { read: bytes_read, total, header_path: true, planned: false, adobe_rgb: false };
    // On a network share the bytes are the wait, so say what this preview actually cost. A window
    // taken from the prefix cost nothing beyond the prefix itself.
    if lcc_pipeline::profiling() {
        eprintln!("[profile] preview {path}: read {} of {} bytes (header {}, window {})", read.read, total, prefix_len, window.len());
    }
    Ok(Some((prefix, window, read)))
}

/// The most times the sparse planner may name ranges before the preview gives up: the plan is
/// monotone (it never asks for a range twice), so a real file needs a handful.
const MAX_PREVIEW_PLAN_ROUNDS: usize = 8;
/// Tenths of a file the planner may have read before the preview gives up and the whole-file path
/// takes over. The import path bounds its own loop the same way; a "preview" that wants most of the
/// file has stopped being one.
const MAX_PREVIEW_PLAN_SHARE: u64 = 6;
/// The largest file the planner path builds its buffer for. The raws it serves are far below this;
/// a file past it is read whole as before rather than allocating its length up front.
const MAX_PREVIEW_PLAN_BYTES: u64 = 1 << 30;
/// The header the quick path is handed on the planner route. The header route grows its prefix to
/// the preview's declared extent, so `quick_image_srgb` can read the file's own EXIF orientation out
/// of it when the preview JPEG carries none; this route reads a bounded prefix instead, big enough
/// for IFD0 (which is where that tag lives) and for a CR3's metadata boxes.
const PLAN_PREFIX: u64 = 64 * 1024;

/// The preview of a container the header-only path cannot answer for, from the byte ranges
/// [`lcc_raw::sparse::preview_plan`] says [`lcc_raw::embedded_preview`] reads.
///
/// The planner is asked about a buffer of the file's whole length in which only the ranges named so
/// far hold bytes, and only those ranges are read: the sensor data in the bulk ranges is not. The
/// buffer is the file's length, which the loader's memory gate already counts, and its untouched
/// pages stay zero and are never written — though on macOS a freed buffer of that size may stay in
/// the allocator's cache rather than going back to the OS (measured on a 38k-photo import, #832), so
/// this path's cost is the bytes read, not a promise about RSS.
///
/// `None` — the caller's cue to read the file whole, exactly as when the header declines — when the
/// planner says it cannot describe the file (ORF and PEF probe from samples; a structure it
/// does not trust), when the ranges it names do not fit the buffer or want most of the file, or when
/// the quick path could not reproduce what the whole-file path shows (the two container facts
/// below). The planner's contract is the one its corpus test asserts over real files (what it loaded
/// gives what the whole file gives), so a window that still fails to decode ends in the same
/// whole-file fallback in [`fs_preview_loader`], never in a wrong picture.
fn planned_preview(file: &mut std::fs::File, path: &str, total: u64, max_edge: usize) -> Result<Option<(Vec<u8>, Vec<u8>, PreviewRead)>, String> {
    use std::io::{Read, Seek, SeekFrom};

    if total > MAX_PREVIEW_PLAN_BYTES {
        return Ok(None);
    }
    let Ok(len) = usize::try_from(total) else { return Ok(None) };
    #[cfg(test)]
    tests::ASKED.with(|r| r.borrow_mut().push(("plan buffer", len as u64)));
    let mut buf = vec![0u8; len];
    let header = read_prefix_at(file, path, PLAN_PREFIX.min(total), total)?;
    let Some(head) = buf.get_mut(..header.len()) else { return Ok(None) };
    head.copy_from_slice(&header);
    let mut loaded = lcc_raw::sparse::Ranges::new();
    loaded.insert(0, header.len() as u64);
    for _ in 0..MAX_PREVIEW_PLAN_ROUNDS {
        match lcc_raw::sparse::preview_plan(&buf, &loaded) {
            lcc_raw::sparse::HeaderPlan::Need(ranges) => {
                let wanted = loaded.total().saturating_add(ranges.total());
                if wanted.saturating_mul(10) > total.saturating_mul(MAX_PREVIEW_PLAN_SHARE) {
                    return Ok(None);
                }
                for &(start, end) in ranges.spans() {
                    let (Ok(a), Ok(b)) = (usize::try_from(start), usize::try_from(end)) else { return Ok(None) };
                    let Some(dst) = buf.get_mut(a..b) else { return Ok(None) };
                    file.seek(SeekFrom::Start(start)).map_err(|e| format!("{path}: {e}"))?;
                    file.read_exact(dst).map_err(|e| format!("{path}: {e}"))?;
                }
                // all of the round's ranges in one merge: an insert apiece moves every span after it (a file of a
                // million strips names a million ranges a round)
                loaded.extend(ranges.spans().iter().copied());
            }
            lcc_raw::sparse::HeaderPlan::Ready => {
                // the plan loads every preview's strips, so the JPEG picked for `max_edge` is the whole file's pick
                let edge = u32::try_from(max_edge).unwrap_or(u32::MAX);
                let Some(window) = lcc_raw::embedded_preview_covering(&buf, edge) else { return Ok(None) };
                // The quick path hands the JPEG to the decoder alone, so what the *container* says
                // about the preview has to be something the bytes it is handed can show. Two container
                // facts change the pixels and are not in the JPEG: the preview's colour space (which
                // the whole-file path applies through `decode_raw_preview`) and, when the JPEG carries
                // no orientation of its own, the file's EXIF orientation. The colour space is read
                // here and handed on ([`PreviewRead::adobe_rgb`]: a Sony α1 writes Adobe RGB previews,
                // which used to send each of them to the whole-file path, issue #1440); a container
                // that says sRGB agrees with the JPEG-only decode (its own declaration, else sRGB).
                // Where the orientation is present and the header cannot answer for it, the
                // whole-file path keeps the preview.
                let adobe_rgb = lcc_raw::embedded_preview_color_space(&buf) == Some(lcc_raw::PreviewColorSpace::AdobeRgb);
                // `extract` copies a TIFF's bytes to hand on its Exif block, so ask the cheap side
                // first: a JPEG that carries its own orientation needs nothing from the container.
                if lcc_meta::extract(&window).orientation.is_none()
                    && lcc_meta::extract(&header).orientation.is_none()
                    && lcc_meta::extract(&buf).orientation.is_some()
                {
                    return Ok(None);
                }
                let read = PreviewRead { read: loaded.total(), total, header_path: true, planned: true, adobe_rgb };
                // A plan-driven preview is the one that used to cost the whole file, so it is worth
                // saying what it cost now too.
                if lcc_pipeline::profiling() {
                    eprintln!("[profile] preview {path}: read {} of {} bytes (plan, window {})", read.read, total, window.len());
                }
                // The planner's buffer is the file's length, so give its pages back the way a decode
                // does (see `fs_pair_loader`).
                drop(buf);
                crate::memory::release();
                return Ok(Some((header, window, read)));
            }
            lcc_raw::sparse::HeaderPlan::Whole(_) => return Ok(None),
        }
    }
    Ok(None)
}

/// The file's first [`lcc_raw::PREVIEW_PREFIX`] bytes (or the whole file when it is shorter),
/// which is what every format [`lcc_raw::bounded_preview`] covers keeps its pointer in.
fn read_prefix(file: &mut std::fs::File, path: &str, total: u64) -> Result<Vec<u8>, String> {
    let len = lcc_raw::PREVIEW_PREFIX.min(usize::try_from(total).unwrap_or(usize::MAX));
    read_prefix_at(file, path, len as u64, total)
}

/// The file's first `len` bytes, read from the start. `total` is the file's size: a `len` past it is refused, so what
/// is allocated never exceeds the file the caller already holds a permit for.
fn read_prefix_at(file: &mut std::fs::File, path: &str, len: u64, total: u64) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    if len > total {
        return Err(format!("{path}: asked for {len} bytes of a {total}-byte file"));
    }
    let len = usize::try_from(len).map_err(|_| format!("{path}: file too large"))?;
    #[cfg(test)]
    tests::ASKED.with(|r| r.borrow_mut().push(("prefix", len as u64)));
    let mut prefix = vec![0u8; len];
    file.seek(SeekFrom::Start(0)).map_err(|e| format!("{path}: {e}"))?;
    file.read_exact(&mut prefix).map_err(|e| format!("{path}: {e}"))?;
    Ok(prefix)
}

/// The most a RAF header's declared preview extent may make [`preview_window`] read and hold: the metadata crate's own
/// reader caps the same JPEG at 64 MiB (`meta/fuji.rs` `MAX_JPEG`), and a real RAF preview is a few megabytes.
const MAX_RAF_PREVIEW_EXTENT: u64 = 64 << 20;

/// How many bytes to read for a RAF whose header declares a preview ending at `extent`, in a file of `total` bytes: the
/// extent clamped to the file (a preview at the file's end may be padded past it), or `None` past
/// [`MAX_RAF_PREVIEW_EXTENT`].
fn raf_prefix_len(extent: u64, total: u64) -> Option<u64> {
    let want = extent.min(total);
    (want <= MAX_RAF_PREVIEW_EXTENT).then_some(want)
}

/// The end of a Fuji RAF's preview block, from the two big-endian u32s every RAF header carries at
/// 84 (offset) and 88 (length) — the same fields `lcc_raw`'s RAF reader uses, read here
/// without the rest of the file so the prefix can be made big enough first.
fn raf_preview_extent(prefix: &[u8]) -> Option<u64> {
    if !prefix.starts_with(b"FUJIFILMCCD-RAW") {
        return None;
    }
    let u32_at = |at: usize| prefix.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]])).map(u64::from);
    let (offset, len) = (u32_at(84)?, u32_at(88)?);
    (offset > 0 && len > 0).then(|| offset.checked_add(len)).flatten()
}

/// The display-ready preview of a raw whose embedded JPEG was already located: the counterpart of
/// [`embedded_preview_srgb`] for [`preview_window`], which does not re-read the container.
/// `adobe_rgb`: the container declares the preview Adobe RGB ([`PreviewRead::adobe_rgb`]), applied
/// as [`decode_raw_preview`] applies it. `None` when the bytes are not a decodable image.
fn quick_image_srgb(header: &[u8], window: &[u8], adobe_rgb: bool, max_edge: usize) -> Option<lcc_raster::Rgba8> {
    let decoded = if adobe_rgb && window.starts_with(&[0xff, 0xd8]) {
        lcc_codecs::decode_jpeg_with_fallback(window, fit_box(max_edge), lcc_codecs::NamedSpace::AdobeRgb)
    } else {
        lcc_codecs::decode(window, fit_box(max_edge))
    };
    let mut d = decoded.ok()?;
    if d.image.width.max(d.image.height) > max_edge {
        d.image = fit(&d.image, max_edge, max_edge, Filter::Box);
        d.alpha = None;
    }
    // The JPEG's own EXIF orientation, else the raw's (from its header), as the whole-file path does
    Some(d.to_srgb8().oriented(preview_orientation(header, d.orientation)))
}

/// The filesystem-backed [`PairLoader`]: the file is read and decoded once, and developed as usual and from the photo's
/// denoised picture. It holds two pictures at once, so it counts for more at the memory gate than a plain load
/// ([`pair_weight`]); otherwise it loads as [`fs_load`] does.
pub fn fs_pair_loader() -> PairLoader {
    pair_loader_on(crate::memory::work_gate(), load_vec_pair)
}

/// [`fs_pair_loader`] at `gate` with `decode` for the decode (the process-wide gate and [`load_vec_pair`] for the loader
/// the session uses; a test passes a gate of its own and a decode that reports what the gate holds while it runs).
fn pair_loader_on(
    gate: &'static crate::memory::WorkGate,
    decode: impl Fn(Vec<u8>, usize, &DenoiseSpec, LoadOptions) -> Result<(Rgb32f, Option<Rgb32f>, SourceInfo), String> + Send + Sync + 'static,
) -> PairLoader {
    Arc::new(move |path: &str, max_edge: usize, spec: &DenoiseSpec, options: LoadOptions| {
        fs_load_on(gate, path, max_edge, pair_weight, |bytes| decode(bytes, max_edge, spec, options.at(path)))
    })
}

/// What a [`fs_pair_loader`] decode counts at the memory gate: two pictures are held at once, so the file's size
/// times 4 (a thumbnail) or 10 (anything larger), the figure this loader always used, and never less than a plain load
/// of the same file ([`load_weight`], which sees the pixels the header declares: a small, well-compressed file of a
/// huge image must not count as small).
fn pair_weight(bytes: &[u8], max_edge: usize) -> usize {
    let per_byte = if max_edge <= crate::media::SourceLevel::Thumb.max_edge() { 4 } else { 10 };
    load_weight(bytes, max_edge).max(bytes.len().saturating_mul(per_byte))
}

/// Filesystem-backed hooks (native). On the web the host installs bytes-based hooks instead.
///
/// Their working memory is bounded by [`crate::memory::work_gate`]: background loads (grid
/// thumbnails, neighbour prefetch: [`crate::memory::in_background`]) and import probes wait while
/// too much is in flight, each counting its file plus the decode's peak ([`load_weight`]);
/// interactive loads (the loupe, exports) never wait — they are counted, so background work
/// yields to them.
pub fn fs_hooks() -> (FileLoader, FileProbe) {
    let loader: FileLoader = Arc::new(|path: &str, max_edge: usize, options: LoadOptions| {
        fs_load(path, max_edge, |bytes| load_vec_with(bytes, max_edge, options.at(path)))
    });
    let probe: FileProbe = Arc::new(|path: &str| probe_file(path, || {}));
    (loader, probe)
}

/// The file probe of [`fs_hooks`]: the file at `path` read, hashed and described. `after_stamp` runs once the file's
/// modification time has been taken and before anything is read (a seam for a test to rewrite the file in that window).
///
/// The modification time is taken BEFORE the read: a file rewritten in place at the same size while it is being read
/// or hashed then carries the older time, and [`probe_still_valid`] sees it as changed at the next scan. Taken after,
/// the new time would stamp the old bytes and the stale probe would be reused.
fn probe_file(path: &str, after_stamp: impl FnOnce()) -> Result<ProbeInfo, String> {
    let stamp = file_modified(path);
    after_stamp();
    // a file still being copied in is left for a later scan (issue #123): its name or an open
    // writer says so before anything is read, its own header (below) after
    if lcc_catalog::incoming::still_being_written(std::path::Path::new(path)) {
        return Err(format!("{path}: {}", lcc_catalog::incoming::STILL_BEING_WRITTEN));
    }
    // a clip is streamed (hash) and its headers read in place: never all of it in memory
    if crate::import::is_video_name(path) {
        let mut info = probe_video_file(std::path::Path::new(path))?;
        info.file_modified = stamp;
        return Ok(info);
    }
    let len = gate_len(path);
    // (as an I/O scheduler job: the wait ends when the job is abandoned, or when memory held by
    // abandoned reads means this file can never fit)
    let _permit = crate::memory::work_gate().acquire_for_job(len).map_err(|e| format!("{path}: {e}"))?;
    let bytes =
        crate::bounded_read::read_bounded(std::path::Path::new(path), crate::bounded_read::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))?;
    // (a short file that hasn't changed for a while is corrupt: the decode below reports it)
    if lcc_catalog::incoming::declared_end_past(&bytes, bytes.len() as u64) && lcc_catalog::incoming::recently_modified(std::path::Path::new(path)) {
        return Err(format!("{path}: {}", lcc_catalog::incoming::STILL_BEING_WRITTEN));
    }
    // pure CPU: the scheduler doesn't count it as the volume's silence (the metadata calls
    // before and after are I/O and stay outside)
    let mut info = {
        let _computing = crate::memory::computing();
        probe_bytes(path, &bytes)?
    };
    info.file_modified = stamp;
    Ok(info)
}

/// The filesystem [`ReducedLoader`]: [`load_vec_reduced`] of the file, gated like [`fs_hooks`]' loader.
pub fn fs_reduced_loader() -> ReducedLoader {
    Arc::new(|path: &str, max_edge: usize, options: LoadOptions| fs_load(path, max_edge, |bytes| load_vec_reduced(bytes, max_edge, options.at(path))))
}

/// The filesystem loader of the loupe's quick picture: [`load_vec_reduced_only`] of the file, gated like
/// [`fs_hooks`]' loader.
pub fn fs_draft_loader() -> ReducedLoader {
    Arc::new(|path: &str, max_edge: usize, options: LoadOptions| {
        fs_load(path, max_edge, |bytes| load_vec_reduced_only(bytes, max_edge, options.at(path)))
    })
}

/// Bytes per pixel a plain (non-raw) decode holds at its peak: the 8-bit samples plus the whole image widened to
/// float (13 for grey, 15 for RGB; measured in #1476). 16-bit samples add a few more.
const DECODE_BYTES_PER_PIXEL: u64 = 18;
/// The same with an ICC profile a lookup table converts (`IccKind::NeedsCms`): two more float copies (39 measured).
const CMS_DECODE_BYTES_PER_PIXEL: u64 = 39;
/// How far into a file an ICC profile's signature is looked for.
const ICC_SCAN: usize = 4 << 20;

/// The working memory a load of `bytes` at `max_edge` holds at its peak, for the memory gate (#1476): the file plus
/// what decoding its pixels takes, from the dimensions in its header. A raw, or a file whose header can't be read,
/// counts its size times the old expansion (3 for a thumbnail, 6 otherwise), which is also the least any file counts.
/// A JPEG decoded at a DCT scale (1/2 to 1/8) counts only the scaled pixels. A profile is assumed to need the slow
/// lookup-table route whenever the file seems to carry one (its `acsp` signature near the start): overcounting only
/// makes background loads wait sooner.
pub(crate) fn load_weight(bytes: &[u8], max_edge: usize) -> usize {
    let len = bytes.len();
    let floor = len.saturating_mul(if max_edge <= crate::media::SourceLevel::Thumb.max_edge() { 3 } else { 6 });
    if lcc_raw::probe(bytes).is_some() {
        return floor;
    }
    let Ok(h) = lcc_codecs::read_header(bytes) else { return floor };
    let mut pixels = u64::from(h.width).saturating_mul(u64::from(h.height));
    if h.format == lcc_codecs::Format::Jpeg {
        let long = u64::from(h.width.max(h.height));
        let want = u64::try_from(max_edge).unwrap_or(u64::MAX).max(1);
        let mut scale = 1u64;
        while scale < 8 && long / (scale * 2) >= want {
            scale *= 2;
        }
        pixels /= scale * scale;
    }
    let head = bytes.get(..len.min(ICC_SCAN)).unwrap_or(bytes);
    let per_pixel = if head.windows(4).any(|w| w == b"acsp") { CMS_DECODE_BYTES_PER_PIXEL } else { DECODE_BYTES_PER_PIXEL };
    let decode = usize::try_from(pixels.saturating_mul(per_pixel)).unwrap_or(usize::MAX);
    len.saturating_add(decode).max(floor)
}

/// The size the memory gate counts for the file at `path` before it is read: its length (a length past `usize` counts
/// as `usize::MAX`, so the gate holds everything else back for it). A file that can't be statted counts nothing:
/// the read that follows fails for the same reason before it holds a byte, so there is nothing to count. Every loader
/// here counts a file this way, so a failed stat never weighs differently from one loader to the next.
fn gate_len(path: &str) -> usize {
    std::fs::metadata(path).map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX)).unwrap_or(0)
}

/// Hold `bytes` at the [`crate::memory::work_gate`]: background work (grid thumbnails, neighbour prefetch) waits its
/// turn, an interactive load is counted and never waits ([`fs_hooks`] explains).
fn gate_acquire(gate: &crate::memory::WorkGate, bytes: usize) -> crate::memory::Permit<'_> {
    if crate::memory::is_background() { gate.acquire(bytes) } else { gate.acquire_urgent(bytes) }
}

/// Read `path` and `load` it, waiting on [`crate::memory::work_gate`] as [`fs_hooks`] explains.
///
/// The file is read under a permit for its size; the decode then holds one for [`load_weight`], which the header
/// can tell (#1476). Between the two the file's bytes are not counted for a moment: holding the first permit while
/// waiting for the second could wait on itself.
fn fs_load<T>(path: &str, max_edge: usize, load: impl FnOnce(Vec<u8>) -> Result<T, String>) -> Result<T, String> {
    fs_load_at(crate::memory::work_gate(), path, max_edge, load)
}

/// [`fs_load`] at `gate`: the plain loader's weight rule ([`load_weight`]) at a gate of the caller's (a test's own).
fn fs_load_at<T>(gate: &crate::memory::WorkGate, path: &str, max_edge: usize, load: impl FnOnce(Vec<u8>) -> Result<T, String>) -> Result<T, String> {
    fs_load_on(gate, path, max_edge, load_weight, load)
}

/// [`fs_load`] with the rule for what the decode counts at the gate: `weight` of the file's bytes and `max_edge`, at `gate`
/// (the process-wide one for every loader; a test passes its own, which no other test's loads count against). This is the
/// one place the permit protocol is written (the size permit for the read, the weighed one for the decode, the release
/// after it), whichever decode and weight a loader brings ([`load_weight`], [`pair_weight`]).
fn fs_load_on<T>(
    gate: &crate::memory::WorkGate,
    path: &str,
    max_edge: usize,
    weight: impl FnOnce(&[u8], usize) -> usize,
    load: impl FnOnce(Vec<u8>) -> Result<T, String>,
) -> Result<T, String> {
    let len = gate_len(path);
    // the photo on screen loads first (#1355)
    crate::memory::yield_to_foreground(crate::memory::FOREGROUND_YIELD_MAX);
    let reading = gate_acquire(gate, len);
    let bytes = lcc_pipeline::meter::time("file read", || {
        crate::bounded_read::read_bounded(std::path::Path::new(path), crate::bounded_read::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))
    })?;
    let weight = weight(&bytes, max_edge);
    drop(reading);
    let _permit = gate_acquire(gate, weight);
    let r = load(bytes);
    // the file, the samples and the intermediate images are gone: give their pages back
    lcc_pipeline::meter::time("memory release", crate::memory::release);
    r
}

/// `path`'s modification time in this computer's time zone (see [`ProbeInfo::file_modified`]);
/// `None` when the filesystem doesn't say or the time is outside 1970..=9999.
fn file_modified(path: &str) -> Option<String> {
    let t = std::fs::metadata(path).ok()?.modified().ok()?;
    let secs = i64::try_from(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()).ok()?;
    lcc_catalog::dates::local(secs)
}

/// Whether the file at `path` is as it was when `info` probed it: still a file, the same size and the same
/// modification time (to the second, as the probe records it). A file edited in place keeps its size when only
/// a few bytes change (an embedded XMP packet rewritten at the same length), so the size alone can't tell; for
/// the same reason a file whose modification time isn't known, now or then, counts as changed (upstream #3607).
pub(crate) fn probe_still_valid(path: &str, info: &ProbeInfo) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    if !meta.is_file() || meta.len() != info.file_size {
        return false;
    }
    match (file_modified(path), info.file_modified.as_deref()) {
        (Some(now), Some(then)) => now == then,
        _ => false,
    }
}

/// The Import tab's browse probe (issue #2522): a file described as [`fs_hooks`]' probe describes it, but a
/// TIFF-based raw (CR2, NEF, ARW, DNG, ORF…) is read without the inside of its image data
/// ([`crate::sparse_read`]) and not hashed (its bytes are not the file's). Anything else, or a raw whose directories
/// don't parse or whose sparse read the probe refuses, is read whole by the full probe, and keeps the hashes that read
/// gave: an import then need not read it again. An import reads a browsed file that has no
/// hashes again with the full probe, so what joins the library carries its hashes.
pub fn fs_browse_probe() -> FileProbe {
    let (_, full) = fs_hooks();
    Arc::new(move |path: &str| browse_probe_file(path, &full, || {}))
}

/// [`fs_browse_probe`] for one file. `full` is the whole-file probe it falls back on; `after_stamp` runs once the
/// file's modification time has been taken and before anything is read (a seam for a test, as [`probe_file`]'s).
///
/// The time is taken BEFORE the read, as [`probe_file`] does: a file rewritten while it is read keeps the older time,
/// so the next scan sees it as changed. The fallbacks to `full` carry this time too: never newer than the bytes read.
fn browse_probe_file(path: &str, full: &FileProbe, after_stamp: impl FnOnce()) -> Result<ProbeInfo, String> {
    let stamp = file_modified(path);
    after_stamp();
    if crate::import::is_video_name(path) || lcc_catalog::incoming::still_being_written(std::path::Path::new(path)) {
        return full(path).map(|info| stamped(info, stamp));
    }
    // (the sparse buffer is the file's size, as the full probe's read: the same memory gate)
    let len = std::fs::metadata(path).map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX)).unwrap_or(0);
    let permit = crate::memory::work_gate().acquire_for_job(len).map_err(|e| format!("{path}: {e}"))?;
    let sparse = match crate::sparse_read::read(std::path::Path::new(path), crate::bounded_read::MAX_MEDIA_BYTES) {
        Ok(Some(s)) => s,
        // not a classic TIFF: the full probe (which takes its own permit), its hashes kept
        Ok(None) => {
            drop(permit);
            return full(path).map(|info| stamped(info, stamp));
        }
        Err(e) => return Err(format!("{path}: {e}")),
    };
    // (as the full probe: a short file still being written is left for a later scan)
    if lcc_catalog::incoming::declared_end_past(&sparse.bytes, sparse.bytes.len() as u64)
        && lcc_catalog::incoming::recently_modified(std::path::Path::new(path))
    {
        return Err(format!("{path}: {}", lcc_catalog::incoming::STILL_BEING_WRITTEN));
    }
    let probed = {
        let _computing = crate::memory::computing();
        probe_bytes_hashed(path, &sparse.bytes, false)
    };
    match probed {
        Ok(info) => Ok(stamped(info, stamp)),
        // (a file the sparse read can't describe may still be one the whole file describes)
        Err(_) => {
            drop(sparse);
            drop(permit);
            full(path).map(|info| stamped(info, stamp))
        }
    }
}

/// `info` with the modification time taken before its file was read ([`browse_probe_file`]).
fn stamped(mut info: ProbeInfo, stamp: Option<String>) -> ProbeInfo {
    info.file_modified = stamp;
    info
}

impl crate::Session {
    /// Install the filesystem file hooks (desktop, CLI, MCP headless), and on macOS the Apple Photos
    /// runner ([`crate::apple_photos::osascript`]; installed, not run).
    pub fn with_fs(mut self) -> Self {
        // installed `.dcp` camera profiles, before anything asks which camera has a colour model
        crate::camera_profiles::install_dcps();
        // the base curve files a user keeps in the settings folder (nothing is bundled)
        crate::base_curves::install_once();
        let (l, p) = fs_hooks();
        self.media.file_loader = Some(l);
        self.media.reduced_loader = Some(fs_reduced_loader());
        self.media.draft_loader = Some(fs_draft_loader());
        self.media.file_probe = Some(p);
        self.media.browse_probe = Some(fs_browse_probe());
        self.media.preview_loader = Some(fs_preview_loader());
        self.media.denoise.loader = Some(fs_pair_loader());
        #[cfg(target_os = "macos")]
        {
            self.apple_photos = Some(crate::apple_photos::osascript());
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        {
            self.trash = Some(crate::disk_delete::system_trash());
        }
        self
    }
}

#[cfg(test)]
pub(crate) mod tests {
    /// Make and Model are kept separately for exports; the label drops a repeated maker (upstream #1618).
    #[test]
    fn imported_camera_keeps_make_and_model() {
        let m = lcc_meta::Metadata { make: Some("Canon".into()), model: Some("Canon IXUS 185".into()), ..Default::default() };
        let (meta, _) = super::meta_of(&m);
        assert_eq!((meta.camera_make.as_str(), meta.camera_model.as_str()), ("Canon", "Canon IXUS 185"));
        assert_eq!(meta.camera, "Canon IXUS 185");
        let m = lcc_meta::Metadata { make: Some("Sony".into()), model: Some("A7 IV".into()), ..Default::default() };
        assert_eq!(super::meta_of(&m).0.camera, "Sony A7 IV");
    }

    /// A raw cut short (still being copied) and a temporary name are refused by the file probe as
    /// still being written (issue #123), which the scans and imports skip.
    #[test]
    fn files_still_being_copied_are_left_for_a_later_scan() {
        let dir = std::env::temp_dir().join(format!("copy-skip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // a TIFF header declaring one strip of 4000 bytes at offset 64, with only 100 of them there
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(b"II*\0");
        b[4..8].copy_from_slice(&8u32.to_le_bytes());
        b[8..10].copy_from_slice(&2u16.to_le_bytes());
        for (at, tag, v) in [(10usize, 0x0111u16, 64u32), (22, 0x0117, 4000)] {
            b[at..at + 2].copy_from_slice(&tag.to_le_bytes());
            b[at + 2..at + 4].copy_from_slice(&4u16.to_le_bytes());
            b[at + 4..at + 8].copy_from_slice(&1u32.to_le_bytes());
            b[at + 8..at + 12].copy_from_slice(&v.to_le_bytes());
        }
        b.extend([0u8; 100]);
        let raw = dir.join("IMG_0001.NEF");
        std::fs::write(&raw, &b).unwrap();
        let part = dir.join("IMG_0002.NEF.part");
        std::fs::write(&part, &b).unwrap();
        let (_, probe) = super::fs_hooks();
        for f in [&raw, &part] {
            let e = probe(&f.to_string_lossy()).unwrap_err();
            assert!(lcc_catalog::incoming::is_still_being_written(&e), "{e}");
        }
        // the same short file, unchanged for an hour, is corrupt: reported, not skipped forever
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&raw).unwrap().set_modified(hour_ago).unwrap();
        if let Err(e) = probe(&raw.to_string_lossy()) {
            assert!(!lcc_catalog::incoming::is_still_being_written(&e), "{e}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_lens_without_a_name_is_shown_by_its_range() {
        // a Nikon DSLR raw: no LensModel, the range from the maker note
        let m = lcc_meta::Metadata { lens_spec: Some([18.0, 135.0, 3.5, 5.6]), ..Default::default() };
        assert_eq!(super::meta_of(&m).0.lens, "18.0-135.0 mm f/3.5-5.6");
        let named =
            lcc_meta::Metadata { lens_model: Some("NIKKOR Z 24-70mm f/4 S".into()), lens_spec: Some([24.0, 70.0, 4.0, 4.0]), ..Default::default() };
        assert_eq!(super::meta_of(&named).0.lens, "NIKKOR Z 24-70mm f/4 S");
        assert_eq!(super::meta_of(&lcc_meta::Metadata::default()).0.lens, "");
    }

    /// What a Nikon maker note states is shown where Exif says nothing, without changing what camera bodies (the Exif
    /// serial) or lens profiles (the Exif name, else the range) go by.
    #[test]
    fn maker_note_values_show_without_changing_bodies_or_profiles() {
        let m = lcc_meta::Metadata {
            lens_spec: Some([70.0, 300.0, 4.5, 6.3]),
            maker_note_lens: Some("AF-P DX Nikkor 70-300mm f/4.5-6.3G ED VR".into()),
            maker_note_serial: Some(" 2000123 ".into()),
            maker_note_iso: Some(50),
            image_number: Some(4321),
            mechanical_shutter_count: Some(1234),
            camera_notes: Some(Box::new(lcc_meta::CameraNotes { active_d_lighting: Some(3), roll_degrees: Some(-1.5), ..Default::default() })),
            ..Default::default()
        };
        let meta = super::meta_of(&m).0;
        assert_eq!(meta.camera_notes, m.camera_notes);
        // the catalog keeps them, and a record without them reads back with none
        let json = serde_json::to_string(&meta).unwrap();
        assert_eq!(serde_json::from_str::<lcc_catalog::Meta>(&json).unwrap().camera_notes, m.camera_notes);
        assert!(!serde_json::to_string(&super::meta_of(&lcc_meta::Metadata::default()).0).unwrap().contains("camera_notes"));
        assert_eq!((meta.lens.as_str(), meta.serial(), meta.iso), ("AF-P DX Nikkor 70-300mm f/4.5-6.3G ED VR", "2000123", Some(50)));
        assert_eq!((meta.image_number, meta.mechanical_shutter_count), (Some(4321), Some(1234)));
        assert_eq!((meta.camera_serial.as_str(), meta.profile_lens()), ("", "70.0-300.0 mm f/4.5-6.3"));
        assert_eq!(crate::sensor_maps::body_key(Some(&meta.camera_serial), Some("_BL1234.NEF")).as_deref(), Some("file:BL"));
        // Exif wins where it speaks
        let exif = lcc_meta::Metadata { serial_number: Some("77".into()), lens_model: Some("From Exif".into()), iso: Some(200), ..m };
        let meta = super::meta_of(&exif).0;
        assert_eq!((meta.lens.as_str(), meta.serial(), meta.iso, meta.profile_lens()), ("From Exif", "77", Some(200), "From Exif"));
        assert_eq!(meta.maker_lens, None);
    }

    /// Keywords from a file keep their hierarchy: the paths of `lr:hierarchicalSubject`, not the
    /// flat names of `dc:subject` that the app's exports (and Lightroom Classic) write besides
    /// them; an exported `travel|Italy|Rome` comes back as itself.
    #[test]
    fn imported_keywords_keep_their_hierarchy() {
        let m = lcc_meta::Metadata {
            keywords: vec!["Rome".into(), "Italy".into(), "travel".into(), "beach".into()],
            hierarchical_keywords: vec!["travel|Italy|Rome".into()],
            ..Default::default()
        };
        assert_eq!(super::meta_of(&m).0.keywords, ["travel|Italy|Rome", "beach"]);
    }

    /// The third-stop speeds between 1/4 s and 4 s — tripod, night and long-exposure work — read as cameras
    /// write them, not rounded to a whole step (issue #1619: 0.4 s showed and exported as 1/2, 1.3 s as 1″).
    #[test]
    fn imported_shutter_speeds_keep_their_step() {
        let shutter = |t: f64| super::meta_of(&lcc_meta::Metadata { exposure_time: Some(t), ..Default::default() }).0.shutter;
        for (t, want) in [
            (0.3, "0.3"),
            (0.4, "0.4"),
            (0.6, "0.6"),
            (0.8, "0.8"),
            (1.3, "1.3\u{2033}"),
            (1.6, "1.6\u{2033}"),
            (2.5, "2.5\u{2033}"),
            (3.2, "3.2\u{2033}"),
        ] {
            assert_eq!(shutter(t), want, "{t} s");
            // ... and the catalog string reads back as the time the file held: what export writes to EXIF/XMP
            let back = lcc_catalog::parse_shutter_seconds(&shutter(t));
            assert!(back.is_some_and(|s| (s - t).abs() < 0.05), "{t} s → {back:?}");
        }
        // times the old rounding already got right are unchanged; a half second reads as cameras show it
        for (t, want) in [(0.004, "1/250"), (0.5, "1/2"), (2.0, "2\u{2033}"), (30.0, "30\u{2033}")] {
            assert_eq!(shutter(t), want, "{t} s");
        }
        assert_eq!(shutter(f64::NAN), "", "no time, no reading");
        assert_eq!(shutter(-1.0), "", "no time, no reading");
    }

    /// The catalog shows a short shutter speed, never the raw f64 (`0.35714285714285715`), while the exact time
    /// survives the catalog JSON into exported metadata and the written file (upstream #1692).
    #[test]
    fn imported_shutter_times_survive_catalog_and_export_metadata() {
        use lcc_catalog::{Catalog, Photo, PhotoId};
        for (t, shown) in [
            (0.4, "0.4"),
            (2.5, "2.5\u{2033}"),
            (30.0, "30\u{2033}"),
            (0.625, "0.625"),
            (1.0 / 2.8, "0.3571"),
            (1.0 / 3.0, "1/3"),
            (0.003, "0.003"),
            (1.0 / 250.0, "1/250"),
            (1.0 / 8000.0, "1/8000"),
        ] {
            let (meta, _) = super::meta_of(&lcc_meta::Metadata { exposure_time: Some(t), ..Default::default() });
            assert_eq!(meta.shutter, shown, "{t}");
            let meta: Meta = serde_json::from_str(&serde_json::to_string(&meta).unwrap()).unwrap();
            let mut photo = Photo::new(PhotoId(1), lcc_catalog::Source::Demo { scene: 0 }, "capture.jpg", "JPEG", 2, 2, "");
            photo.meta = meta;
            let o = crate::export::ExportOptions::default();
            let exported = crate::export::export_metadata(&photo, &Catalog::new(), &o).unwrap();
            assert_eq!(exported.exposure_time, Some(t), "{t}");
            let bytes = crate::export::encode_with_metadata(&lcc_raster::Rgba8::new(2, 2), &o, Some(&exported)).unwrap();
            let back = lcc_meta::extract(&bytes).exposure_time.unwrap();
            assert!((back - t).abs() < 0.000001, "{t}: {back}");
        }
    }

    #[test]
    fn psd_probe_reads_embedded_capture_time_gps_and_title() {
        let capture = lcc_meta::DateTime::parse_iso("2023-05-14T14:40:39").unwrap();
        let metadata = lcc_meta::Metadata {
            capture_time: Some(capture),
            gps: Some(lcc_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }),
            title: Some("PSD metadata".into()),
            ..Default::default()
        };
        let bytes = crate::tests_xmp::synthetic_psd_with_metadata(&metadata);
        let probe = probe_bytes("metadata.psd", &bytes).unwrap();
        assert_eq!(probe.captured.as_deref(), Some("2023-05-14T14:40:39"));
        assert_eq!(probe.meta.gps, Some((45.0, 7.0)));
        assert_eq!(probe.meta.title, "PSD metadata");
    }

    use super::*;
    use lcc_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};

    /// Which white-balance scale a raw gets (issue #730): a file with matrices of its own is absolute from them; a
    /// fitted-look file is absolute through its camera's measured matrices, which only read the as-shot
    /// multipliers as Kelvin; any other raw stays relative (6500 / 0 = as shot). The catalog's decision from the
    /// format and camera string agrees.
    #[test]
    fn white_balance_scale_follows_the_files_matrices_then_the_cameras() {
        use lcc_raw::{ColorData, RawFormat};
        let meta = |make: &str, model: &str| lcc_meta::Metadata { make: Some(make.into()), model: Some(model.into()), ..Default::default() };
        let mul = Some([2.2f32, 1.0, 1.6]);
        let d65 = lcc_color::D65;
        // a covered camera: Kelvin through the spectral matrices, near the daylight these multipliers describe
        let a7m3 = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), mul, &meta("SONY", "ILCE-7M3"));
        assert!(!a7m3.own_matrix && !a7m3.relative && a7m3.legacy_relative && a7m3.scale_white.is_some());
        let (t, tint) = a7m3.as_shot(d65);
        assert!((3500.0..7000.0).contains(&t) && t != 6500.0 && tint.abs() < 30.0 && t.fract() == 0.0 && tint.fract() == 0.0, "{t} {tint}");
        assert!(!lcc_catalog::relative_wb_camera("ARW", "SONY ILCE-7M3"));
        // the same camera without multipliers: the scale is Kelvin still, the white falls back to the tags' (D65)
        let bare = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), None, &meta("SONY", "ILCE-7M3"));
        assert!(bare.legacy_relative && bare.scale_white.is_none());
        assert_eq!(bare.as_shot(d65), {
            let (t, tint) = xy_to_temp_tint(d65);
            (t.round(), tint.round())
        });
        // a camera with neither measured matrices nor presets but a row of dcraw's matrix table (the DSLR-A100):
        // Kelvin through that matrix, edits from before marked legacy, a daylight-ish reading of daylight multipliers
        let a100 = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), mul, &meta("SONY", "DSLR-A100"));
        assert!(!a100.relative && a100.legacy_relative && a100.scale_white.is_some());
        let (t, _) = a100.as_shot(d65);
        assert!((3000.0..9000.0).contains(&t), "{t}");
        assert!(!lcc_catalog::relative_wb_camera("ARW", "SONY DSLR-A100"));
        assert!(matches!(a100.dng_white(&ColorData::default(), d65), DngWhite::Matrices(_)));
        // a camera no table covers: relative, whatever the multipliers
        let none = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), mul, &meta("HASSELBLAD", "Lunar"));
        assert!(none.relative && !none.legacy_relative && none.scale_white.is_none());
        assert_eq!(none.as_shot(d65), (6500.0, 0.0));
        assert!(lcc_catalog::relative_wb_camera("ARW", "HASSELBLAD Lunar"));
        // a camera without matrices whose presets give the scale: Kelvin through them, Sony's daylight preset as
        // 5500 K or so; without presets in the file the scale is Kelvin still, the white the tags' (D65)
        let g = |r: f32, b: f32| [r / 1024.0, 1.0, b / 1024.0];
        let presets = lcc_raw::kelvin_presets::KelvinPresets::new([
            (2500.0, g(1336.0, 3672.0)),
            (3200.0, g(1720.0, 2620.0)),
            (4500.0, g(2256.0, 1880.0)),
            (6000.0, g(2680.0, 1544.0)),
            (8500.0, g(3136.0, 1300.0)),
        ]);
        let with = ColorData { kelvin_presets: presets, ..Default::default() };
        let a99m2 = WbScaleOf::new(RawFormat::Arw, &with, Some(g(2500.0, 1668.0)), &meta("SONY", "ILCA-99M2"));
        assert!(!a99m2.own_matrix && !a99m2.relative && a99m2.legacy_relative && a99m2.scale_white.is_some());
        let (t, tint) = a99m2.as_shot(d65);
        assert!((5000.0..6000.0).contains(&t) && tint.abs() < 10.0 && t.fract() == 0.0, "{t} {tint}");
        assert!(!lcc_catalog::relative_wb_camera("ARW", "SONY ILCA-99M2"));
        // a Canon body without matrices, through the presets its ColorData lists (PowerShot G1 X Mark III, a
        // Daylight shot with the camera's white balance shifted towards blue: below Daylight's 5651 K)
        let canon = lcc_raw::kelvin_presets::KelvinPresets::from_unordered([
            (5651.0, g(1418.0, 1357.0)),
            (7505.0, g(1653.0, 1171.0)),
            (6594.0, g(1533.0, 1259.0)),
            (3174.0, g(963.0, 2016.0)),
            (8529.0, g(1807.0, 1080.0)),
        ]);
        let with_canon = ColorData { kelvin_presets: canon, ..Default::default() };
        let g1x3 = WbScaleOf::new(RawFormat::Cr2, &with_canon, Some(g(1264.0, 1537.0)), &meta("Canon", "Canon PowerShot G1 X Mark III"));
        assert!(!g1x3.relative && g1x3.scale_white.is_some());
        let (t, tint) = g1x3.as_shot(d65);
        assert!((4300.0..5200.0).contains(&t) && tint.abs() < 10.0, "{t} {tint}");
        assert!(!lcc_catalog::relative_wb_camera("CR2", "Canon Canon PowerShot G1 X Mark III"));
        let bare = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), mul, &meta("SONY", "ILCA-99M2"));
        assert!(bare.legacy_relative && bare.scale_white.is_none());
        // data the camera balanced already (Sony's downsized lossless ARW: unit multipliers) read As Shot from the
        // levels it balanced them with, through the presets and through measured matrices alike; read as unit
        // multipliers, the ILCE-7M3's matrices would put them near 1700 K
        let balanced = ColorData { balanced_as_shot: Some(g(2500.0, 1668.0)), ..with.clone() };
        let ycbcr = WbScaleOf::new(RawFormat::Arw, &balanced, Some([1.0; 3]), &meta("SONY", "ILCA-99M2"));
        assert_eq!(ycbcr.as_shot(d65), a99m2.as_shot(d65));
        let balanced = ColorData { balanced_as_shot: mul, ..Default::default() };
        let ycbcr = WbScaleOf::new(RawFormat::Arw, &balanced, Some([1.0; 3]), &meta("SONY", "ILCE-7M3"));
        assert_eq!(ycbcr.as_shot(d65), a7m3.as_shot(d65));
        let unit = WbScaleOf::new(RawFormat::Arw, &ColorData::default(), Some([1.0; 3]), &meta("SONY", "ILCE-7M3"));
        assert!(unit.as_shot(d65).0 < 2500.0, "{:?}", unit.as_shot(d65));
        // every Sony body but the three without presets is covered (the ILCE-1 included)
        let a1 = WbScaleOf::new(RawFormat::Arw, &with, Some(g(2500.0, 1668.0)), &meta("SONY", "ILCE-1"));
        assert!(!a1.relative && a1.scale_white.is_some() && !lcc_catalog::relative_wb_camera("ARW", "SONY ILCE-1"));
        // presets in a file whose camera isn't named as a Sony body: relative, as the catalog decides from the camera alone
        let other = WbScaleOf::new(RawFormat::Arw, &with, mul, &meta("HASSELBLAD", "Lunar"));
        assert!(other.relative && other.scale_white.is_none());
        let unknown = WbScaleOf::new(RawFormat::Nef, &ColorData::default(), mul, &lcc_meta::Metadata::default());
        assert!(unknown.relative && unknown.as_shot(d65) == (6500.0, 0.0));
        // a file with matrices of its own (DNG): absolute from them, no matter whose camera
        let own = ColorData { illuminant: [21, 0], color_matrix: [Some(lcc_color::Mat3::IDENTITY), None], ..Default::default() };
        let dng = WbScaleOf::new(RawFormat::Dng, &own, mul, &meta("SONY", "ILCE-7M3"));
        assert!(dng.own_matrix && !dng.relative && !dng.legacy_relative && dng.scale_white.is_none());
        let xy = lcc_color::cct::temp_tint_to_xy(4200.0, 12.0);
        assert_eq!(dng.as_shot(xy), (4200.0, 12.0));
        assert!(!lcc_catalog::relative_wb_camera("DNG", "SONY ILCE-7M3"));
    }

    /// A Fujifilm X-Trans III body reads Kelvin through the neutral pair its RAF stores (issue #730); without the pair
    /// in the file, or on a body with matrices (X-T3), nothing changes.
    #[test]
    fn a_fujifilm_x_trans_iii_raf_reads_kelvin_through_its_neutral_pair() {
        use lcc_raw::{ColorData, RawFormat};
        let meta = |make: &str, model: &str| lcc_meta::Metadata { make: Some(make.into()), model: Some(model.into()), ..Default::default() };
        let a = [366.0f32 / 302.0, 1.0, 866.0 / 302.0];
        let d65 = [646.0f32 / 302.0, 1.0, 498.0 / 302.0];
        let pair = lcc_raw::kelvin_presets::KelvinPresets::from_neutral_pair(a, d65);
        assert!(pair.is_some());
        let with = ColorData { kelvin_presets: pair, ..Default::default() };
        let xt20 = WbScaleOf::new(RawFormat::Raf, &with, Some(d65), &meta("FUJIFILM", "X-T20"));
        assert!(!xt20.relative && xt20.scale_white.is_some());
        let (t, tint) = xt20.as_shot(lcc_color::cct::temp_tint_to_xy(6500.0, 0.0));
        assert!((6000.0..7000.0).contains(&t) && tint.abs() < 25.0, "{t} {tint}");
        assert!(!lcc_catalog::relative_wb_camera("RAF", "FUJIFILM X-T20"));
        let bare = WbScaleOf::new(RawFormat::Raf, &ColorData::default(), Some(d65), &meta("FUJIFILM", "X-T20"));
        assert!(bare.scale_white.is_none());
    }

    /// A merged DNG (Photo Merge) of a raw without colour matrices shows the As Shot temperature and tint its source
    /// shows, on every scale: through the measured matrices (ILCE-7M3), through the presets (ILCA-99M2), the relative
    /// scale's 6500 K / 0 (ILCE-7M2) and a file's own white (an unfitted format). Merges of real ILCE-7M3 brackets
    /// opened at 6113–7307 K / +115 where the ARWs show 3932–5268 K / +7.
    #[test]
    fn a_merged_dng_shows_the_white_balance_its_source_shows() {
        use lcc_raw::{ColorData, RawFormat};
        let meta = |make: &str, model: &str| lcc_meta::Metadata { make: Some(make.into()), model: Some(model.into()), ..Default::default() };
        let g = |r: f32, b: f32| [r / 1024.0, 1.0, b / 1024.0];
        let presets = lcc_raw::kelvin_presets::KelvinPresets::new([
            (2500.0, g(1336.0, 3672.0)),
            (3200.0, g(1720.0, 2620.0)),
            (4500.0, g(2256.0, 1880.0)),
            (6000.0, g(2680.0, 1544.0)),
            (8500.0, g(3136.0, 1300.0)),
        ]);
        let with_presets = ColorData { kelvin_presets: presets, ..Default::default() };
        let cases = [
            (RawFormat::Arw, ColorData::default(), [2.5039f32, 1.0, 1.5078], meta("SONY", "ILCE-7M3")),
            (RawFormat::Arw, with_presets, g(2500.0, 1668.0), meta("SONY", "ILCA-99M2")),
            (RawFormat::Arw, ColorData::default(), [2.2, 1.0, 1.6], meta("SONY", "DSLR-A100")),
            (RawFormat::Rw2, ColorData::default(), [2.0, 1.0, 1.4], meta("Panasonic", "DC-G9")),
        ];
        for (format, color, mul, meta) in cases {
            let own = lcc_raw::color::as_shot_white_of(&color, Some(mul));
            let source = WbScaleOf::new(format, &color, Some(mul), &meta);
            let t = lcc_raw::color::camera_transform_of(&color, own);
            let dng = crate::camera_preview::dng_colour(&color, &source.dng_white(&color, own), &t, None).unwrap();
            let merged = WbScaleOf::new(RawFormat::Dng, &dng, None, &meta);
            let shown = source.as_shot(own);
            assert_eq!(merged.as_shot(lcc_raw::color::as_shot_white_of(&dng, None)), shown, "{:?}", meta.model);
        }
    }

    /// A RAF whose preview pointer is in its header, then a large raw tail the reader must not need.
    fn raf_with_embedded_jpeg(jpeg: &[u8], tail: usize) -> Vec<u8> {
        let head = 160;
        let mut f = vec![0u8; head];
        f.get_mut(..16).expect("head").copy_from_slice(b"FUJIFILMCCD-RAW ");
        f.get_mut(84..88).expect("jpeg offset").copy_from_slice(&(head as u32).to_be_bytes());
        f.get_mut(88..92).expect("jpeg length").copy_from_slice(&(jpeg.len() as u32).to_be_bytes());
        f.extend_from_slice(jpeg);
        f.extend(std::iter::repeat_n(0x33u8, tail));
        f
    }

    /// A raw's preview is read from its header and its JPEG only. Every preview used to cost a
    /// whole-file read, which on a 56 MB RAF over a network share is ten times the bytes and ten
    /// times the wait (measured: 2.5 s local against 25.6 s over SMB, DSCF9492.RAF). The pixels the
    /// quick path produces must equal the whole-file path's, exactly.
    #[test]
    fn preview_loading_reads_only_the_header_and_the_jpeg() {
        let (w, h) = (48u32, 32u32);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 13 % 251) as u8).collect();
        let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
        let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
        let file = raf_with_embedded_jpeg(&jpeg, 200_000);
        let dir = crate::tests_xmp::temp_dir("preview-window");
        let path = dir.join("dscf0001.raf");
        std::fs::write(&path, &file).unwrap();
        let path = path.to_string_lossy().into_owned();
        let max_edge = 512;

        let (header, window, read) = preview_window(&path, max_edge).expect("the file reads").expect("it has a preview");
        assert_eq!(header.len(), lcc_raw::PREVIEW_PREFIX, "the header prefix is bounded");
        assert!(read.header_path, "the header path is what answered");
        assert!(!read.planned, "a RAF pointer in the header needs no planner");
        assert_eq!(read.total, file.len() as u64);
        assert!(read.fraction() < 0.5, "the read is a fraction of the file: {read:?}");
        assert!(window.len() < file.len() / 2, "the raw tail must not be read: {} of {} bytes", window.len(), file.len());

        // The quick path and the whole-file path agree byte for byte.
        let quick = quick_image_srgb(&header, &window, read.adobe_rgb, max_edge).expect("the window holds a decodable preview");
        let whole = embedded_preview_srgb(&file, max_edge).expect("the whole file decodes too");
        assert_eq!((quick.width, quick.height), (whole.width, whole.height), "same preview size");
        assert_eq!(quick.data, whole.data, "byte for byte");

        // A file with no locatable preview declines (the caller then reads it whole), a missing file errors.
        let plain = dir.join("plain.jpg");
        std::fs::write(&plain, &jpeg).unwrap();
        assert!(preview_window(&plain.to_string_lossy(), max_edge).expect("a plain file reads").is_none());
        assert!(preview_window(&dir.join("nope.raf").to_string_lossy(), max_edge).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a fixture's IFD0 says about itself: the tag that makes `probe` call the file a raw, the
    /// file's own orientation, and the EXIF colour space the container declares for its preview.
    #[derive(Clone, Copy, Default)]
    struct Fixture {
        dng: bool,
        sony: bool,
        /// A Nikon: with the two directories the writer makes, a NEF.
        nikon: bool,
        /// The Nikon maker note's `ColorSpace` (0x001e): 1 = sRGB, 2 = Adobe RGB.
        nikon_space: Option<u16>,
        orientation: Option<u16>,
        /// EXIF `ColorSpace` (0xA001): 1 = sRGB, 0xFFFF with an "R03" InteropIndex = Adobe RGB.
        color_space: Option<u16>,
    }

    /// A TIFF-family raw no header field points into: IFD0 is the JPEG-compressed preview strip (the
    /// shape a DNG's `PreviewImage`, a CR2's or an ARW's preview takes), IFD1 a CFA "sensor" strip of
    /// `tail` bytes. The writer puts each IFD's table after its own chunk, so a `strip` bigger than
    /// the plan's bounded header puts IFD0 (and any orientation tag in it) out of that header's reach.
    fn tiff_with_preview_strip(strip: &[u8], tail: usize, what: Fixture) -> Vec<u8> {
        tiff_with_preview_strips(strip, &[], tail, what)
    }

    /// [`tiff_with_preview_strip`] that also keeps the `smaller` JPEGs in sub-IFDs of IFD0, as an ARW keeps its
    /// 1616 px preview beside the full-size one.
    fn tiff_with_preview_strips(strip: &[u8], smaller: &[&[u8]], tail: usize, what: Fixture) -> Vec<u8> {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
        let mut preview = IfdBuilder::new();
        if what.dng {
            preview.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
        }
        if what.sony {
            preview.set(t::MAKE, Value::Ascii("SONY".into()));
        }
        if what.nikon {
            preview.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
        }
        if let Some(space) = what.nikon_space {
            // the note's own TIFF header, then a directory of one SHORT: ColorSpace
            let mut note = b"Nikon\0\x02\x10\0\0II*\0\x08\0\0\0\x01\0\x1e\0\x03\0\x01\0\0\0".to_vec();
            note.extend(space.to_le_bytes());
            note.extend([0u8; 6]);
            let mut exif = IfdBuilder::new();
            exif.set(t::MAKER_NOTE, Value::Undefined(note));
            preview.set_child(t::EXIF_IFD, exif);
        }
        if let Some(o) = what.orientation {
            preview.set(t::ORIENTATION, Value::Short(vec![o]));
        }
        if let Some(space) = what.color_space {
            let mut exif = IfdBuilder::new();
            exif.set(0xA001, Value::Short(vec![space]));
            if space == 0xFFFF {
                let mut interop = IfdBuilder::new();
                interop.set(0x0001, Value::Undefined(b"R03".to_vec()));
                exif.set_child(t::INTEROP_IFD, interop);
            }
            preview.set_child(t::EXIF_IFD, exif);
        }
        preview.set(t::COMPRESSION, Value::Short(vec![7]));
        preview.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::RGB]));
        preview.set(t::IMAGE_WIDTH, Value::Long(vec![48]));
        preview.set(t::IMAGE_LENGTH, Value::Long(vec![32]));
        preview.set_image(ImageData::Strips { rows_per_strip: 32, strips: vec![strip.to_vec()] });
        for jpeg in smaller {
            let mut sub = IfdBuilder::new();
            sub.set(t::COMPRESSION, Value::Short(vec![7]));
            sub.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::RGB]));
            sub.set(t::IMAGE_WIDTH, Value::Long(vec![48]));
            sub.set(t::IMAGE_LENGTH, Value::Long(vec![32]));
            sub.set_image(ImageData::Strips { rows_per_strip: 32, strips: vec![jpeg.to_vec()] });
            preview.add_sub_ifd(sub);
        }
        let mut raw = IfdBuilder::new();
        raw.set(t::COMPRESSION, Value::Short(vec![1]));
        raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
        raw.set(t::IMAGE_WIDTH, Value::Long(vec![6000]));
        raw.set(t::IMAGE_LENGTH, Value::Long(vec![4000]));
        raw.set_image(ImageData::Strips { rows_per_strip: 4000, strips: vec![vec![0x33u8; tail]] });
        TiffWriter::default().write(&[preview, raw]).expect("the fixture writes")
    }

    /// A raw whose preview only its tags locate — a Canon CR3's JPEG track, a TIFF raw whose preview
    /// tag sits past the prefix — is read in part too: `sparse::preview_plan` names the ranges
    /// `embedded_preview` reads, so the preview strip is read and the sensor strip is not. The pixels
    /// must equal the whole-file path's, exactly; a file the planner cannot describe must decline
    /// rather than guess, so the caller keeps reading it whole.
    #[test]
    fn preview_loading_plans_the_ranges_it_needs() {
        let (w, h) = (48u32, 32u32);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 29 % 241) as u8).collect();
        let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
        let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
        let file = tiff_with_preview_strip(&jpeg, 400_000, Fixture { dng: true, ..Default::default() });
        let dir = crate::tests_xmp::temp_dir("preview-plan");
        let path = dir.join("preview.dng");
        std::fs::write(&path, &file).unwrap();
        let path = path.to_string_lossy().into_owned();
        let max_edge = 512;

        let (header, window, read) = preview_window(&path, max_edge).expect("the file reads").expect("the plan locates its preview");
        assert_eq!(header.len(), PLAN_PREFIX as usize, "the plan's header is bounded");
        assert!(read.planned, "the planner is what answered");
        assert!(read.header_path, "and it is still a bounded read");
        assert_eq!(read.total, file.len() as u64);
        assert!(read.fraction() < 0.5, "the read is a fraction of the file: {read:?} of {} bytes", file.len());
        assert!(window.len() < file.len() / 2, "the sensor strip must not be read: {} of {} bytes", window.len(), file.len());

        // The plan path and the whole-file path agree byte for byte.
        let quick = quick_image_srgb(&header, &window, read.adobe_rgb, max_edge).expect("the window holds a decodable preview");
        let whole = embedded_preview_srgb(&file, max_edge).expect("the whole file decodes too");
        assert_eq!((quick.width, quick.height), (whole.width, whole.height), "same preview size");
        assert_eq!(quick.data, whole.data, "byte for byte");

        // The same structure without the tag that makes it a raw: the planner declines, and the
        // caller's whole-file read is what answers (no guessing at what a file might hold).
        let not_a_raw = tiff_with_preview_strip(&jpeg, 400_000, Fixture::default());
        std::fs::write(&path, &not_a_raw).unwrap();
        assert!(preview_window(&path, max_edge).expect("the file reads").is_none(), "an unknown container falls back");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A raw that keeps several JPEGs is shown, on the plan route as on the whole-file path, from the smallest one that
    /// covers the box (`embedded_preview_covering`). The plan route used to hand on the largest whatever the size: an
    /// A7R VI ARW's 9984 × 6656 JPEG for a 512 px thumbnail instead of its 1616 × 1080 one.
    #[test]
    fn preview_loading_plans_the_smallest_covering_jpeg() {
        let jpeg = |w: u32, h: u32| {
            let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 31 % 247) as u8).collect();
            encode_jpeg(&EncodeImage::new(w, h, 3, Samples::U8(&rgb)), 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap()
        };
        let (big, small) = (jpeg(96, 64), jpeg(48, 32));
        assert!(big.len() > small.len(), "the full-size JPEG is the largest");
        let file = tiff_with_preview_strips(&big, &[&small], 400_000, Fixture { dng: true, ..Default::default() });
        let dir = crate::tests_xmp::temp_dir("preview-plan-covering");
        let path = dir.join("two-previews.dng");
        std::fs::write(&path, &file).unwrap();
        let path = path.to_string_lossy().into_owned();

        for (edge, want, which) in [(48, &small, "small"), (49, &big, "full-size"), (usize::MAX, &big, "full-size")] {
            let (header, window, read) = preview_window(&path, edge).expect("the file reads").expect("the plan locates its preview");
            assert!(read.planned, "the planner is what answered");
            assert!(&window == want, "a {edge} px box takes the {which} JPEG");
            let quick = quick_image_srgb(&header, &window, read.adobe_rgb, edge).expect("the window holds a decodable preview");
            let whole = embedded_preview_srgb(&file, edge).expect("the whole file decodes too");
            assert_eq!(
                (quick.width, quick.height, quick.data),
                (whole.width, whole.height, whole.data),
                "{edge} px: the plan and the whole file agree"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A JPEG of `w` × `h` with strong colours, so an Adobe RGB declaration changes its pixels.
    fn colourful_jpeg(w: u32, h: u32) -> Vec<u8> {
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 23 % 233) as u8).collect();
        encode_jpeg(&EncodeImage::new(w, h, 3, Samples::U8(&rgb)), 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap()
    }

    /// A portrait, Adobe RGB NEF with a full-size and a smaller preview, and a sensor strip.
    fn portrait_adobe_nef(big: &[u8], small: &[u8]) -> Vec<u8> {
        let what = Fixture { nikon: true, nikon_space: Some(2), orientation: Some(6), ..Default::default() };
        tiff_with_preview_strips(big, &[small], 400_000, what)
    }

    /// A NEF's header probe reads sensor samples, but its preview needs none of them: the preview is
    /// read in part, with the JPEG, colour space and orientation the whole file gives, while the
    /// header plan still asks for everything.
    #[test]
    fn a_nef_preview_is_read_in_part() {
        use lcc_raw::sparse::{HeaderPlan, Ranges, header_plan};
        let (big, small) = (colourful_jpeg(96, 64), colourful_jpeg(48, 32));
        let file = portrait_adobe_nef(&big, &small);
        assert_eq!(lcc_raw::probe(&file), Some(lcc_raw::RawFormat::Nef), "the premise");
        assert_eq!(lcc_raw::embedded_preview_color_space(&file), Some(lcc_raw::PreviewColorSpace::AdobeRgb), "the premise");
        let mut loaded = Ranges::new();
        loaded.insert(0, file.len() as u64);
        assert_eq!(header_plan(&file, &loaded), HeaderPlan::Whole("its header probe reads samples"));

        let dir = crate::tests_xmp::temp_dir("preview-plan-nef");
        let path = dir.join("portrait.nef").to_string_lossy().into_owned();
        std::fs::write(&path, &file).unwrap();
        for (edge, jpeg) in [(48, &small), (49, &big), (usize::MAX, &big)] {
            let (header, window, read) = preview_window(&path, edge).expect("the file reads").expect("a NEF's preview is planned");
            assert!(read.planned && read.adobe_rgb, "{read:?}");
            assert!(read.fraction() < 0.5, "the sensor strip is not read: {read:?}");
            assert!(&window == jpeg, "the JPEG the whole file would pick for {edge}");
            let quick = quick_image_srgb(&header, &window, read.adobe_rgb, edge).expect("the window decodes");
            let whole = embedded_preview_srgb(&file, edge).expect("the whole file decodes too");
            assert!(quick.height > quick.width, "portrait");
            assert_eq!((quick.width, quick.height, quick.data), (whole.width, whole.height, whole.data), "{edge} px");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A NEF cut short, or with preview pointers that lead nowhere, shows what reading it whole
    /// shows: the same picture or none, never another one.
    #[test]
    fn a_damaged_nef_shows_what_the_whole_file_shows() {
        let (big, small) = (colourful_jpeg(96, 64), colourful_jpeg(48, 32));
        let file = portrait_adobe_nef(&big, &small);
        let at = |jpeg: &[u8]| file.windows(jpeg.len()).position(|w| w == jpeg).expect("the file holds the JPEG");
        let mut damaged: Vec<(String, Vec<u8>)> = Vec::new();
        for jpeg in [&big, &small] {
            let start = at(jpeg);
            for cut in [start, start + 2, start + jpeg.len() / 2, start + jpeg.len()] {
                damaged.push((format!("cut at {cut}"), file[..cut].to_vec()));
            }
            // the pointer to this JPEG leads past the end of the file
            let mut lying = file.clone();
            let pointer = (start as u32).to_le_bytes();
            let hits: Vec<usize> = (0..lying.len() - 4).filter(|&i| lying[i..i + 4] == pointer).collect();
            assert!(!hits.is_empty(), "the premise: the file points at the JPEG");
            for i in hits {
                lying[i..i + 4].copy_from_slice(&0x7fff_ffffu32.to_le_bytes());
            }
            damaged.push((format!("pointer to {start} past the end"), lying));
            // the pointer leads to bytes that are no JPEG
            let mut blank = file.clone();
            blank[start..start + 4].fill(0);
            damaged.push((format!("no JPEG at {start}"), blank));
        }
        damaged.push(("half the sensor strip".into(), file[..file.len() - 200_000].to_vec()));

        let dir = crate::tests_xmp::temp_dir("preview-plan-nef-damaged");
        let path = dir.join("damaged.nef").to_string_lossy().into_owned();
        let loader = fs_preview_loader();
        for (what, bytes) in &damaged {
            std::fs::write(&path, bytes).unwrap();
            for edge in [48, 512, usize::MAX] {
                let pixels = |p: Option<lcc_raster::Rgba8>| p.map(|p| (p.width, p.height, p.data));
                assert_eq!(pixels(loader(&path, edge)), pixels(embedded_preview_srgb(bytes, edge)), "{what}, {edge} px");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file whose preview the quick path could not show the way the whole-file path does is left to
    /// the whole file. Here the orientation tag sits in an IFD0 past the bounded header (its chunk is
    /// bigger than that header) and the preview JPEG carries none of its own, so a window read would
    /// come out unrotated where the whole-file path rotates it — the plan must decline instead of
    /// handing on a wrong picture.
    #[test]
    fn preview_loading_declines_an_orientation_only_the_whole_file_shows() {
        let (w, h) = (48u32, 32u32);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 17 % 239) as u8).collect();
        let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
        let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
        // the strip (what the IFD's chunk covers) is padded past the plan's header, which is what puts
        // IFD0 out of its reach; `embedded_preview` trims back to the JPEG's end-of-image
        let mut strip = jpeg.clone();
        strip.extend(std::iter::repeat_n(0u8, PLAN_PREFIX as usize));
        let file = tiff_with_preview_strip(&strip, 400_000, Fixture { dng: true, orientation: Some(6), ..Default::default() });
        let dir = crate::tests_xmp::temp_dir("preview-plan-orientation");
        let path = dir.join("rotated.dng");
        std::fs::write(&path, &file).unwrap();
        let path = path.to_string_lossy().into_owned();

        assert_eq!(lcc_meta::extract(&file).orientation, Some(Orientation::from_exif(6)), "the fixture states an orientation");
        assert!(lcc_meta::extract(&file[..PLAN_PREFIX as usize]).orientation.is_none(), "which the bounded header cannot see");
        assert!(lcc_meta::extract(&jpeg).orientation.is_none(), "and the preview JPEG carries none of its own");
        assert!(preview_window(&path, usize::MAX).expect("the file reads").is_none(), "the whole-file path keeps it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A container can declare what its preview JPEG is in, and the whole-file path applies that
    /// declaration (`decode_raw_preview`). The planned path reads it too and the quick decode applies
    /// it, so a container that declares Adobe RGB (a Sony α1's ARW) is read in part like any other and
    /// shows the same pixels as the whole-file path (issue #1440; it used to be read whole) — and one
    /// that declares sRGB (what most bodies write) keeps the fast path as before.
    #[test]
    fn preview_loading_applies_a_container_colour_space() {
        use lcc_raw::PreviewColorSpace;
        let (w, h) = (48u32, 32u32);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 23 % 233) as u8).collect();
        let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
        let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
        let dir = crate::tests_xmp::temp_dir("preview-plan-space");
        let path = dir.join("space.arw");
        let path = path.to_string_lossy().into_owned();

        let adobe = tiff_with_preview_strip(&jpeg, 400_000, Fixture { sony: true, color_space: Some(0xFFFF), ..Default::default() });
        assert_eq!(lcc_raw::embedded_preview_color_space(&adobe), Some(PreviewColorSpace::AdobeRgb), "the fixture declares Adobe RGB");
        std::fs::write(&path, &adobe).unwrap();
        let (header, window, read) = preview_window(&path, usize::MAX).expect("the file reads").expect("the plan answers for Adobe RGB too");
        assert!(read.planned && read.adobe_rgb, "{read:?}");
        assert!(read.fraction() < 0.5, "the sensor strip is not read: {read:?}");
        let quick = quick_image_srgb(&header, &window, read.adobe_rgb, 512).expect("the window decodes");
        let whole = embedded_preview_srgb(&adobe, 512).expect("the whole file decodes too");
        assert_eq!(quick.data, whole.data, "the space is applied as the whole-file path applies it");
        let plain = quick_image_srgb(&header, &window, false, 512).expect("the window decodes");
        assert_ne!(plain.data, whole.data, "and it changes the pixels (the fixture's colours are saturated enough)");

        let srgb = tiff_with_preview_strip(&jpeg, 400_000, Fixture { sony: true, color_space: Some(1), ..Default::default() });
        assert_eq!(lcc_raw::embedded_preview_color_space(&srgb), Some(PreviewColorSpace::Srgb), "the fixture declares sRGB");
        std::fs::write(&path, &srgb).unwrap();
        let (_, window, read) = preview_window(&path, usize::MAX).expect("the file reads").expect("sRGB is what the JPEG-only decode assumes");
        assert!(read.planned && !read.adobe_rgb, "the plan still answers");
        assert!(window.starts_with(&[0xff, 0xd8]), "and hands on the JPEG");
    }

    /// A scan's probe is reused only for a file as it was: a file rewritten at the same size has another
    /// modification time, and a file with no known time on either side counts as changed (upstream #3607).
    #[test]
    fn a_probe_is_reused_only_for_a_file_with_the_same_size_and_modification_time() {
        let dir = std::env::temp_dir().join(format!("lcc-probe-valid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.jpg");
        std::fs::write(&path, [0u8; 10]).unwrap();
        let path = path.to_string_lossy().to_string();
        let now = file_modified(&path);
        assert!(now.is_some());
        let probed = |size: u64, modified: Option<String>| ProbeInfo { file_size: size, file_modified: modified, ..ProbeInfo::default() };
        assert!(probe_still_valid(&path, &probed(10, now.clone())));
        assert!(!probe_still_valid(&path, &probed(9, now.clone())), "another size");
        assert!(!probe_still_valid(&path, &probed(10, None)), "no time when probed");
        let earlier = std::fs::metadata(&path).unwrap().modified().unwrap() - std::time::Duration::from_secs(3600);
        let earlier_secs = earlier.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!(!probe_still_valid(&path, &probed(10, lcc_catalog::dates::local(earlier_secs as i64))), "rewritten since");
        assert!(!probe_still_valid(&dir.join("gone.jpg").to_string_lossy(), &probed(10, now)), "gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A JPEG with no date in its metadata (an export saved without it) takes the file's date, as
    /// in Lightroom, instead of grouping under "Unknown Date"; a dated one keeps its capture time.
    #[test]
    fn undated_files_take_the_file_date() {
        let dir = std::env::temp_dir().join(format!("lcc-undated-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rgb = vec![128u8; 16 * 16 * 3];
        let img = EncodeImage::new(16, 16, 3, Samples::U8(&rgb));
        let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
        let path = dir.join("export.jpg");
        std::fs::write(&path, &jpeg).unwrap();
        let path = path.to_string_lossy().to_string();
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let want = lcc_catalog::dates::local(mtime as i64).unwrap();
        let (_, probe) = fs_hooks();
        let info = probe(&path).unwrap();
        assert_eq!(info.captured, None, "the file itself has no date");
        assert_eq!(info.file_modified.as_deref(), Some(want.as_str()));
        let mut s = crate::Session::new().with_fs();
        let r = crate::import::import(&mut s, &[path], crate::import::ImportMode::Add).unwrap();
        let id = lcc_catalog::PhotoId(r.imported[0]);
        assert_eq!(s.catalog.photo(id).unwrap().captured.as_deref(), Some(want.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The memory gate counts a well-compressed image by its pixels, not its file size (#1476); a JPEG decoded at a
    /// DCT scale counts less, and junk counts its size.
    #[test]
    fn the_load_weight_follows_the_pixels_not_the_file() {
        let (w, h) = (1600u32, 1200u32);
        let flat = vec![90u8; (w * h * 3) as usize];
        let img = EncodeImage::new(w, h, 3, Samples::U8(&flat));
        let png = lcc_codecs::encode_png(&img, &EncodeMeta::default()).unwrap();
        let pixels = (w * h) as usize;
        let full = load_weight(&png, usize::MAX);
        assert!(full >= pixels * 15, "{full} for {pixels} px in {} bytes", png.len());
        assert!(full >= png.len() * 6);
        let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
        let (big, small) = (load_weight(&jpeg, usize::MAX), load_weight(&jpeg, 200));
        assert!(small < big && small >= jpeg.len() * 3, "{small} vs {big}");
        // hostile: junk and an empty file count their size and never panic
        assert_eq!(load_weight(b"not an image", usize::MAX), 12 * 6);
        assert_eq!(load_weight(&[], 0), 0);
        assert_eq!(load_weight(&png[..png.len() / 2], usize::MAX), png.len() / 2 * 6);
    }

    /// Issue #367: probes read headers, not pixels, and report what the decode-based probe did:
    /// oriented dimensions (EXIF orientation 6 swaps them), metadata, the error for a truncated
    /// file or one that isn't an image.
    #[test]
    fn image_probe_reads_headers_like_the_decode_did() {
        let (w, h) = (300u32, 200u32);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 7 % 251) as u8).collect();
        let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
        for o in [None, Some(1), Some(6), Some(3), Some(8)] {
            let exif = o.map(lcc_codecs::exif::minimal_exif);
            let meta = EncodeMeta { exif: exif.as_deref(), ..Default::default() };
            let jpeg = encode_jpeg(&img, 90, ChromaSubsampling::S420, &meta).unwrap();
            let png = lcc_codecs::encode_png(&img, &meta).unwrap();
            for (name, bytes) in [("a.jpg", &jpeg), ("a.png", &png)] {
                let p = probe_bytes(name, bytes).unwrap();
                // what the probe computed from a decode before
                let d = lcc_codecs::decode(bytes, lcc_codecs::DecodeOptions::fit(64, 64)).unwrap();
                let swap = Orientation::from_exif(d.orientation).swaps_axes();
                let want = if swap { (d.source_height, d.source_width) } else { (d.source_width, d.source_height) };
                assert_eq!((p.width, p.height), want, "{name} {o:?}");
                assert_eq!((p.width, p.height), if matches!(o, Some(6 | 8)) { (h, w) } else { (w, h) }, "{name} {o:?}");
                assert_eq!(p.kind, MediaKind::Image);
                assert_eq!(p.format, if name == "a.jpg" { "JPEG" } else { "PNG" });
                assert_eq!(p.file_size, bytes.len() as u64);
                assert!(p.content_hash.is_some());
                assert!(probe_bytes(name, &bytes[..bytes.len() / 2]).is_err(), "{name}: truncated file accepted");
            }
        }
        assert!(probe_bytes("x.jpg", b"not an image").is_err());
        // video clips are catalogued as videos by extension (their streams are probed by the video backend)
        for name in ["a.mp4", "B.MOV", "c.m2ts", "d.webm", "e.MXF"] {
            let p = probe_bytes(name, b"\0\0\0\x18ftypisom").unwrap();
            assert_eq!(p.kind, MediaKind::Video, "{name}");
            assert!(crate::import::is_supported(std::path::Path::new(name)), "{name}");
        }
    }

    /// Issue #1212: a transparent PNG develops on white (what renders, previews, exports and contact sheets
    /// start from), not on the black its transparent pixels store.
    #[test]
    fn transparent_png_develops_on_white() {
        let rgba = [200, 40, 40, 255, 0, 0, 0, 0];
        let png = lcc_codecs::encode_png(&EncodeImage::new(2, 1, 4, Samples::U8(&rgba)), &EncodeMeta::default()).unwrap();
        let (img, _) = load_bytes(&png, 64).unwrap();
        assert!(img.get(0, 0)[0] > 0.3 && img.get(0, 0)[1] < 0.1, "{:?}", img.get(0, 0));
        assert!(img.get(1, 0).iter().all(|&c| (c - 1.0).abs() < 1e-4), "{:?}", img.get(1, 0));
    }

    /// Issue #548: a small preview bins the mosaic by 8; specular points that clip a single green sample
    /// of a block on a grey surface must not become green speckles (the block's green used to take the
    /// clip level, which highlight reconstruction then kept).
    #[test]
    fn coarse_binning_keeps_specular_points_neutral() {
        let (w, h) = (256usize, 192usize);
        // grey after the file's white balance (as-shot neutral 0.5 : 1 : 0.7), brighter to the right
        let neutral = [0.5f32, 1.0, 0.7];
        let cfa = lcc_raw::Cfa::bayer("RGGB").unwrap();
        let mut data: Vec<u16> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let v = (0.3 + 0.2 * x as f32 / w as f32) * neutral[cfa.color_at(x, y).min(2) as usize];
                (256.0 + v * (16000.0 - 256.0)).round() as u16
            })
            .collect();
        // one clipped green sample (RGGB: even row, odd column) in every other 8 × 8 block
        for by in 0..h / 8 {
            for bx in (by % 2..w / 8).step_by(2) {
                data[(by * 8 + 4) * w + bx * 8 + 5] = 16000;
            }
        }
        let bytes = crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, None, Default::default());
        let raw = lcc_raw::decode(&bytes).unwrap();
        assert_eq!(bin_factor(&raw, 32), Some(8));
        let (img, _) = load_bytes(&bytes, 32).unwrap();
        assert_eq!((img.width, img.height), (32, 24));
        let worst = img.data.iter().map(|p| p[1] / ((p[0] + p[2]) / 2.0).max(1e-6)).fold(0.0f32, f32::max);
        assert!(worst < 1.12, "green speckles: green {worst:.2}× the other channels");
    }

    #[test]
    fn cached_denoise_uses_the_same_white_balance_profile_and_orientation_as_plain_raw() {
        use lcc_denoise::product;
        use lcc_raw::{DngWriteOptions, Method, Orientation, profile::HsvTable, write_dng};
        let dir = crate::tests_xmp::temp_dir("denoise-color-finish");
        let fixture = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        let mut raw = lcc_raw::decode(&fixture).unwrap();
        raw.orientation = Orientation::Rotate90;
        raw.color.baseline_exposure = 0.5;
        raw.color.profile.look_table =
            Some(HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[23.0, 0.65, 0.8]; 2], srgb_value: false });
        let bytes = write_dng(&raw, &DngWriteOptions::default()).unwrap();
        let decoded = lcc_raw::decode(&bytes).unwrap();
        assert!(decoded.color.profile.look_table.is_some());
        // A cache containing the ordinary demosaic must undergo the identical downstream finish.
        let camera_rgb = decoded.develop(Method::Ahd).unwrap();
        let key = "synthetic-color-finish";
        let path = dir.join("same.lcdn");
        product::write(&path, &camera_rgb, key).unwrap();
        let spec = DenoiseSpec { product: path, key: key.into(), ..Default::default() };
        let (ordinary, _) = load_bytes(&bytes, 2048).unwrap();
        let (plain, cached, _) = load_vec_pair(bytes, 2048, &spec, LoadOptions::default()).unwrap();
        assert_eq!(plain.data, ordinary.data, "requesting a twin must not change the ordinary path");
        let cached = cached.unwrap();
        assert_eq!((plain.width, plain.height), (24, 32));
        assert_eq!((cached.width, cached.height), (plain.width, plain.height));
        let worst = plain.data.iter().zip(&cached.data).flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| (a - b).abs())).fold(0.0f32, f32::max);
        // The plain member may demosaic on the GPU (#1377): where the device's rounding tips AHD's
        // homogeneity count it takes the other, equally good candidate (crates/gpu/src/demosaic.rs), and this
        // test's deliberately extreme look table amplifies one candidate switch to about 0.01. A finish bug
        // (the double application this guards against) moves every pixel, not one: it still clears 0.002.
        assert!(worst < 0.012, "color finish differs beyond cache half-float rounding and demosaic rounding: {worst}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Luminance (from linear RGB), smoothed over 3 × 3, minus its 9 × 9 local mean: tone differences between a
    /// render and a camera JPEG mostly cancel, edges remain. The smoothing keeps pixel-scale noise out (process V8's
    /// 8 × 8 ordered dither on 8-bit output, sensor noise): in a featureless corner that noise alone passed the
    /// detail floor of [`patch_shift`] and was correlated against the JPEG's own (rwl-leica-dlux7, ncc 0.15).
    fn detail(w: usize, h: usize, lum: impl Fn(usize, usize) -> f32) -> Vec<f32> {
        let raw: Vec<f32> = (0..w * h).map(|i| lum(i % w, i / w)).collect();
        let boxed = |l: &[f32], x: usize, y: usize, r: usize| {
            let (x0, x1, y0, y1) = (x.saturating_sub(r), (x + r + 1).min(w), y.saturating_sub(r), (y + r + 1).min(h));
            let m = (y0..y1).flat_map(|yy| (x0..x1).map(move |xx| (xx, yy))).map(|(xx, yy)| l[yy * w + xx]).sum::<f32>();
            m / ((x1 - x0) * (y1 - y0)) as f32
        };
        let l: Vec<f32> = (0..w * h).map(|i| boxed(&raw, i % w, i / w, 1)).collect();
        (0..w * h).map(|i| l[i] - boxed(&l, i % w, i / w, 4)).collect()
    }

    /// The integer shift (within ±`r` px) of the `p × p` patch of `a` at `(x, y)` that best matches `b`, with its
    /// normalised cross-correlation, or `None` when the patch has too little detail to tell.
    fn patch_shift(a: &[f32], b: &[f32], w: usize, (x, y): (usize, usize), p: usize, r: i64) -> Option<((i64, i64), f32)> {
        let pa: Vec<f32> = (0..p * p).map(|i| a[(y + i / p) * w + x + i % p]).collect();
        let na = pa.iter().map(|v| v * v).sum::<f32>().sqrt();
        if na < 1e-3 * p as f32 {
            return None;
        }
        let mut best = (f32::MIN, (0, 0));
        for dy in -r..=r {
            for dx in -r..=r {
                let (bx, by) = (x as i64 + dx, y as i64 + dy);
                let (mut dot, mut nb) = (0.0f32, 0.0f32);
                for i in 0..p {
                    for j in 0..p {
                        let v = b[(by as usize + i) * w + bx as usize + j];
                        dot += pa[i * p + j] * v;
                        nb += v * v;
                    }
                }
                let c = dot / (na * nb.sqrt()).max(1e-12);
                if c > best.0 {
                    best = (c, (dx, dy));
                }
            }
        }
        Some((best.1, best.0))
    }

    /// A smaller image area than the sensor (DX on a full-frame body) was never checked against the camera's JPEG: its
    /// correction is read, but does not start on.
    #[test]
    fn a_cropped_image_area_does_not_start_on() {
        let mut raw = lcc_raw::probe_info(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        raw.opcodes.list3 =
            vec![lcc_raw::Opcode::WarpRectilinear { planes: vec![[1.0, -0.05, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() }];
        raw.format = lcc_raw::RawFormat::Nef;
        let window = |origin: [usize; 2], size: [usize; 2]| lcc_raw::SensorWindow { sensor: [8288, 5520], origin, size };
        for (stated, on) in [(None, true), (Some(window([0, 0], [8288, 5520])), true), (Some(window([1440, 960], [5408, 3600])), false)] {
            let (lens, _) = crate::lens_profiles::resolve_raw(&raw, stated, Default::default, None).unwrap();
            assert_eq!(lens.on_by_default, on, "{stated:?}");
        }
    }

    /// A small Z 8 NEF with in-file distortion data and a stated sensor window (`CropHiSpeed`: sensor, size, origin).
    fn z_nef(window: [u16; 6]) -> Vec<u8> {
        use lcc_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value, tags as t};
        let rational = |v: f64| {
            let mut b = ((v * f64::from(1 << 20)).round() as i32).to_le_bytes().to_vec();
            b.extend_from_slice(&(1i32 << 20).to_le_bytes());
            b
        };
        // DistortionInfo: version, mode 3 (on), radius 21.6 mm, 4 terms, three coefficients, no zoom
        let mut d = vec![0u8; 84];
        d[..6].copy_from_slice(b"0100\x03\x01");
        d[8..16].copy_from_slice(&[0x9a, 0x59, 0x01, 0x00, 0x00, 0x10, 0x00, 0x00]);
        d[16..20].copy_from_slice(&4u32.to_le_bytes());
        for (at, k) in [(20, 0.02), (28, 0.01), (36, -0.1)] {
            d[at..at + 8].copy_from_slice(&rational(k));
        }
        for at in [44, 52, 64] {
            d[at..at + 8].copy_from_slice(&rational(0.0));
        }
        let mut info = IfdBuilder::new();
        info.set(0x0005, Value::Undefined(d));
        let mut nef_info = b"Nikon\0\x01\x03\0\0".to_vec();
        nef_info.extend(TiffWriter::new(ByteOrder::Little, false).write(&[info]).unwrap());
        let mut raw = IfdBuilder::new();
        raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
        raw.set(t::IMAGE_WIDTH, Value::Long(vec![6]));
        raw.set(t::IMAGE_LENGTH, Value::Long(vec![4]));
        raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
        raw.set(t::COMPRESSION, Value::Short(vec![t::compression::NONE]));
        raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
        raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
        raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![2, 1, 1, 0]));
        raw.set(0xc7d5, Value::Undefined(nef_info));
        raw.set_image(ImageData::Strips { rows_per_strip: 4, strips: vec![vec![0u8; 6 * 4 * 2]] });
        let mut note = IfdBuilder::new();
        note.set(0x001b, Value::Short([3].into_iter().chain(window).collect()));
        let mut maker_note = b"Nikon\0\x02\x10\0\0".to_vec();
        maker_note.extend(TiffWriter::new(ByteOrder::Big, false).write(&[note]).unwrap());
        let mut exif = IfdBuilder::new();
        exif.set(t::MAKER_NOTE, Value::Undefined(maker_note));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
        ifd0.set(t::MODEL, Value::Ascii("NIKON Z 8".into()));
        ifd0.set_child(t::EXIF_IFD, exif);
        ifd0.add_sub_ifd(raw);
        TiffWriter::new(ByteOrder::Big, false).write(&[ifd0]).unwrap()
    }

    /// A probe of the file itself: a checked body's correction starts on for its normal image area, and not where the
    /// file states a smaller one, also when the stated window can't be matched to the stored frame.
    #[test]
    fn a_probed_nef_starts_on_only_for_the_whole_image_area() {
        for (window, on) in [([6, 4, 6, 4, 0, 0], true), ([100, 80, 6, 4, 36, 0], false), ([100, 80, 8, 4, 36, 0], false)] {
            let info = super::probe_bytes("a.NEF", &z_nef(window)).unwrap();
            assert!(info.lens_from_file && info.preview_only.is_none(), "{window:?}: {info:?}");
            assert_eq!(info.embedded_lens.map(|l| (l.on_by_default, l.warp.is_some())), Some((on, true)), "{window:?}");
        }
    }

    /// A checked body's raw that can't be decoded yet imports with the camera's correction on, as its read will confirm.
    #[test]
    fn an_undecodable_raw_of_a_checked_body_starts_with_the_correction_on() {
        // `by`: something else switches the box on itself, so it is not the camera's to take back: no stand-in
        for (model, preview_only, by, on, stand_in) in [
            ("NIKON Z 9", true, "", true, true),
            ("NIKON Z 9", false, "", false, false),
            ("NIKON D850", true, "", false, false),
            ("NIKON Z 9", true, "preset", true, false),
            ("NIKON Z 9", true, "sidecar", true, false),
        ] {
            let dir = std::env::temp_dir().join(format!("lcc-pending-lens-{preview_only}-{on}-{by}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("a.NEF"), b"raw").unwrap();
            if by == "sidecar" {
                let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:HasSettings="True" crs:LensProfileEnable="1"/></rdf:RDF></x:xmpmeta>"#;
                std::fs::write(dir.join("a.xmp"), xmp).unwrap();
            }
            let mut s = crate::Session::new().with_fs();
            if by == "preset" {
                s.presets.push(lcc_develop::Preset {
                    id: "user.lens".into(),
                    name: "lens".into(),
                    group: "User".into(),
                    settings: serde_json::json!({"optics": {"lens_profile": true}}),
                    favorite: false,
                    builtin: false,
                });
                // (a raw shown from its embedded picture gets the default for rendered files)
                s.import_defaults.other_preset = Some("user.lens".into());
            }
            s.media.file_probe = Some(std::sync::Arc::new(move |_| {
                Ok(crate::media::ProbeInfo {
                    format: "NEF".into(),
                    kind: lcc_catalog::MediaKind::Raw,
                    width: 20,
                    height: 10,
                    content_hash: Some("h".into()),
                    preview_only: preview_only.then(|| "not decodable yet".to_string()),
                    meta: lcc_catalog::Meta { camera_model: model.into(), ..Default::default() },
                    ..Default::default()
                })
            }));
            s.execute("library.import", &serde_json::json!({"paths": [dir.join("a.NEF").to_string_lossy()]})).unwrap();
            let p = s.catalog.photos().next().unwrap();
            assert_eq!(p.develop.optics.lens_profile, on, "{model}, preview only = {preview_only}, {by}");
            assert_eq!(p.embedded_lens.is_some(), stand_in, "{model}, {by}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_camera_corrects_its_own_lens_only_in_its_raw_from_a_checked_body() {
        for (extension, model, own) in [
            ("NEF", "NIKON Z 9", true),
            ("nef", "NIKON Z 9 ", true),
            ("NEFX", "NIKON Z f", true),
            ("JPG", "NIKON Z 9", false),
            ("", "NIKON Z 9", false),
            ("NEF", "NIKON D850", false),
            ("NEF", "", false),
        ] {
            assert_eq!(camera_corrects_lens(extension, model), own, "{extension} {model:?}");
        }
    }

    /// Only Nikon's own in-file correction is marked as one the camera applies itself.
    #[test]
    fn a_nef_correction_starts_on_and_a_dngs_is_not_marked() {
        let mut raw = lcc_raw::probe_info(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        raw.opcodes.list3 =
            vec![lcc_raw::Opcode::WarpRectilinear { planes: vec![[1.0, -0.05, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() }];
        for (format, orientation, marked) in [
            (lcc_raw::RawFormat::Nef, lcc_geom::Orientation::Normal, true),
            (lcc_raw::RawFormat::Nef, lcc_geom::Orientation::Rotate90, true),
            (lcc_raw::RawFormat::Dng, lcc_geom::Orientation::Normal, false),
        ] {
            (raw.format, raw.orientation) = (format, orientation);
            assert_eq!(embedded_lens(&raw).unwrap().on_by_default, marked, "{format:?} {orientation:?}");
        }
    }

    #[test]
    fn corpus_a7cr_warp_keeps_coordinates_after_orientation_and_resizing() {
        use lcc_geom::{Orientation, Point};
        use lcc_pipeline::optics::Warp;
        let root = lcc_brand::env_os("CORPUS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"));
        for name in ["arw-sony-a7cr-compressed.arw", "arw-sony-a7cr-lossless-l.arw"] {
            let Ok(mut bytes) = std::fs::read(root.join("raw").join(name)) else { continue };
            let off = lcc_raw::probe_info(&bytes).unwrap();
            assert!(embedded_lens(&off).is_none());
            let tiff = lcc_tiff::Tiff::parse(&bytes).unwrap();
            let at = tiff.find(0x7036).unwrap().offset as usize;
            let mut enabled = Vec::new();
            tiff.order.put_u16(&mut enabled, 17);
            bytes[at..at + 2].copy_from_slice(&enabled);
            let mut raw = lcc_raw::probe_info(&bytes).unwrap();
            raw.orientation = Orientation::Normal;
            let mut settings = lcc_develop::DevelopSettings::default();
            settings.optics.lens_profile = true;
            let base_lens = embedded_lens(&raw).unwrap();
            let base = Warp::from_settings(9504.0, 6336.0, &settings, Some(&base_lens));
            for orientation in 1..=8 {
                let o = Orientation::from_exif(orientation);
                raw.orientation = o;
                let lens = embedded_lens(&raw).unwrap();
                for edge in [1200.0, 2560.0, 9504.0] {
                    let scale = edge / 9504.0;
                    let (w, h) = if o.swaps_axes() { (6336.0 * scale, edge) } else { (edge, 6336.0 * scale) };
                    let oriented = Warp::from_settings(w, h, &settings, Some(&lens));
                    for (x, y) in [(0.05, 0.1), (0.5, 0.5), (0.9, 0.8)] {
                        let point = Point::new(x * 9504.0, y * 6336.0);
                        let source = base.corrected_to_source(point, 1);
                        let (px, py) = o.map(point.x, point.y, 9504.0, 6336.0);
                        let (sx, sy) = o.map(source.x, source.y, 9504.0, 6336.0);
                        let got = oriented.corrected_to_source(Point::new(px * scale, py * scale), 1);
                        assert!((got.x - sx * scale).hypot(got.y - sy * scale) < 1e-8, "{name} orientation {orientation} edge {edge}");
                    }
                }
            }
        }
    }

    /// Issue #256: public Panasonic / Leica raws (skipped without the corpus) are corrected for distortion the way the
    /// camera corrected its own JPEG (tag 0x0119): at the corners of the frame, the render with "Enable Profile
    /// Corrections" lines up with the embedded JPEG within 2 px at 640 px, while the uncorrected render of the wide
    /// lenses is far off. A file shot with the camera's correction off (DMC-GH1) carries no correction.
    #[test]
    fn corpus_rw2_distortion_matches_the_camera_jpeg() {
        let dir = lcc_brand::env_os("CORPUS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
            .join("raw");
        let Ok(gh1) = std::fs::read(dir.join("rw2-panasonic-gh1.rw2")) else {
            lcc_testkit::skip!(Corpus, "{} absent", dir.display());
            return;
        };
        assert_eq!(probe_bytes("gh1.rw2", &gh1).unwrap().embedded_lens, None, "correction off: nothing to apply");
        assert_eq!(load_bytes(&gh1, 320).unwrap().1.lens, None);

        // (file, how far off (px) the uncorrected corners are at the least, if they match within ±R at all)
        let files = [
            ("rw2-panasonic-fz1000m2-4x3.rw2", 8), // 9.1 mm, ~13 % at the corners
            ("rwl-leica-dlux7.rwl", 8),            // 10.9 mm, ~13 %
            ("rw2-panasonic-gx80.rw2", 8),         // 14 mm, ~8 %
            ("rw2-panasonic-gh6.rw2", 3),          // 20 mm, ~1.6 %
            ("rw2-panasonic-s9.rw2", 3),           // 45 mm, 3 % zoom after the correction
            ("rw2-panasonic-g9.rw2", 0),           // 40 mm, ~0.5 %
        ];
        const EDGE: usize = 640;
        const P: usize = 64;
        const R: i64 = 12;
        for (name, off_at_least) in files {
            let bytes = std::fs::read(dir.join(name)).unwrap();
            let probed = probe_bytes(name, &bytes).unwrap();
            assert!(probed.embedded_lens.is_some_and(|l| l.warp.is_some()), "{name}: no distortion correction read");
            let (src, info) = load_bytes(&bytes, 2 * EDGE).unwrap();
            assert_eq!(info.lens, probed.embedded_lens, "{name}: probe and decode disagree");
            // Convert to DNG keeps it: the same correction, as the DNG's own `WarpRectilinear`
            let dng = lcc_raw::write_dng(&lcc_raw::decode(&bytes).unwrap(), &Default::default()).unwrap();
            assert_eq!(probe_bytes("x.dng", &dng).unwrap().embedded_lens, probed.embedded_lens, "{name}: lost in the DNG");
            let mut s = lcc_develop::DevelopSettings::default();
            let render = |s: &lcc_develop::DevelopSettings| lcc_pipeline::render(&src, &info, s, &lcc_pipeline::RenderRequest::fit(EDGE, EDGE)).image;
            let before = render(&s);
            s.optics.lens_profile = true;
            let after = render(&s);
            let (w, h) = (after.width, after.height);
            assert_eq!((before.width, before.height), (w, h));
            // the camera JPEG shows the whole sensor; a render in an in-camera aspect ratio is its centre
            let (cam, _) = load_embedded_preview(&bytes, 4 * EDGE).unwrap();
            let (cw, ch) = (cam.width as f64, cam.height as f64);
            let (sw, sh) = if cw / ch > w as f64 / h as f64 { (ch * w as f64 / h as f64, ch) } else { (cw, cw * h as f64 / w as f64) };
            let cam = cam.crop(((cw - sw) / 2.0).round() as usize, ((ch - sh) / 2.0).round() as usize, sw.round() as usize, sh.round() as usize);
            let cam = lcc_raster::resample::resize(&cam, w, h, Filter::Mitchell);
            let lin = |v: u8| (v as f32 / 255.0).powf(2.2);
            let lum8 = |im: &lcc_raster::Rgba8, x: usize, y: usize| {
                let p = im.data[y * im.width + x];
                0.3 * lin(p[0]) + 0.6 * lin(p[1]) + 0.1 * lin(p[2])
            };
            let reference = detail(w, h, |x, y| {
                let p = cam.data[y * w + x];
                0.3 * p[0] + 0.6 * p[1] + 0.1 * p[2]
            });
            let (db, da) = (detail(w, h, |x, y| lum8(&before, x, y)), detail(w, h, |x, y| lum8(&after, x, y)));
            let m = R as usize + 4;
            let corners = [(m, m), (w - m - P, m), (m, h - m - P), (w - m - P, h - m - P)];
            let mut measured = 0;
            for c in corners {
                let Some(((dx, dy), ca)) = patch_shift(&da, &reference, w, c, P, R) else { continue };
                measured += 1;
                assert!(dx.abs() <= 2 && dy.abs() <= 2 && ca >= 0.5, "{name}: corrected corner {c:?} off by ({dx}, {dy}) px, ncc {ca}");
                if off_at_least > 0
                    && let Some(((bx, by), cb)) = patch_shift(&db, &reference, w, c, P, R)
                {
                    let off = bx.abs().max(by.abs()) >= off_at_least || cb < 0.3;
                    assert!(off, "{name}: uncorrected corner {c:?} already within ({bx}, {by}) px, ncc {cb}");
                }
            }
            assert!(measured >= 2, "{name}: only {measured} corners with detail");
        }
    }

    /// A CR3-shaped file (not decodable yet) whose only content is a `PRVW` preview box.
    pub(crate) fn cr3_with_preview(w: u32, h: u32) -> Vec<u8> {
        let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
        let jpeg = encode_jpeg(&EncodeImage::new(w, h, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
        let mut b = b"\0\0\0\x18ftypcrx \0\0\0\x01crx isom".to_vec();
        b.extend_from_slice(&((24 + jpeg.len()) as u32).to_be_bytes());
        b.extend_from_slice(b"PRVW\0\0\0\0\0\x01");
        b.extend_from_slice(&(w as u16).to_be_bytes());
        b.extend_from_slice(&(h as u16).to_be_bytes());
        b.extend_from_slice(b"\0\x01");
        b.extend_from_slice(&(jpeg.len() as u32).to_be_bytes());
        b.extend_from_slice(&jpeg);
        b
    }

    /// [`cr3_with_preview`] plus a full-size CRX raw track whose `CMP1` coding header is garbage:
    /// the container parses, the raw data doesn't (`RawError::Corrupt`, not `Unsupported`).
    fn cr3_with_corrupt_raw(w: u32, h: u32) -> Vec<u8> {
        let bx = |kind: &[u8; 4], body: &[u8]| [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat();
        let mut craw = vec![0u8; 82];
        craw[24..26].copy_from_slice(&(w as u16).to_be_bytes());
        craw[26..28].copy_from_slice(&(h as u16).to_be_bytes());
        craw.extend(bx(b"CMP1", &[0xff; 4]));
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend(bx(b"CRAW", &craw));
        let stsz = [0u32, 16, 1].map(u32::to_be_bytes).concat();
        let co64 = [&[0u8, 0, 0, 0, 0, 0, 0, 1][..], &0u64.to_be_bytes()].concat();
        let stbl = [bx(b"stsd", &stsd), bx(b"stsz", &stsz), bx(b"co64", &co64)].concat();
        let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &bx(b"stbl", &stbl))));
        let preview = cr3_with_preview(w, h);
        [&preview[..24], &bx(b"moov", &trak), &preview[24..]].concat()
    }

    /// A CR3 whose raw data fails to decode, for any reason, still opens from its embedded JPEG:
    /// CR3s did before the CRX decoder, which is verified on few bodies (PR #279 review).
    #[test]
    fn corrupt_cr3_falls_back_to_embedded_preview() {
        let b = cr3_with_corrupt_raw(48, 32);
        let err = lcc_raw::decode(&b).expect_err("the fixture's raw data is corrupt");
        assert!(!matches!(err, lcc_raw::RawError::Unsupported(_)), "{err}");
        let p = probe_bytes("x.cr3", &b).unwrap();
        assert_eq!((p.width, p.height, p.kind, p.format.as_str()), (48, 32, MediaKind::Raw, "CR3"));
        assert!(p.preview_only.is_some_and(|why| why.contains("CR3")));
        let (img, src) = load_bytes(&b, 24).unwrap();
        assert_eq!((img.width, img.height), (24, 16));
        assert!(!src.raw);
        // other formats still report a corrupt file as an error
        let mut dng = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        dng.truncate(dng.len() / 2);
        assert!(load_bytes(&dng, 24).is_err());
    }

    /// Issue #138: a DNG's own profile look (hue/saturation map, look table, tone curve) is
    /// applied when it's developed — Lightroom-converted DNGs rendered flat and muted without it.
    #[test]
    fn dng_profile_look_is_applied() {
        use lcc_raw::profile::{HsvTable, ProfileLook, ToneCurve};
        let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        let mut raw = lcc_raw::decode(&plain).unwrap();
        let sat = |img: &Rgb32f| {
            img.data.iter().map(|p| (p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])) / p[0].max(p[1]).max(p[2]).max(1e-6)).sum::<f32>()
                / img.data.len() as f32
        };
        let (before, info) = load_bytes(&plain, 64).unwrap();
        assert!(sat(&before) > 0.05, "the synthetic scene is coloured");
        assert!(info.camera_tone.is_none());
        // a map that removes all saturation, and a tone curve
        let grey = HsvTable { hue_divisions: 4, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 0.0, 1.0]; 8], srgb_value: false };
        raw.color.profile = ProfileLook {
            hue_sat_map: [Some(grey), None],
            look_table: None,
            tone_curve: ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.3, 1.0, 1.0]),
            gain_table_map: None,
        };
        let with = lcc_raw::write_dng(&raw, &Default::default()).unwrap();
        let (after, info) = load_bytes(&with, 64).unwrap();
        assert!(sat(&after) < 1e-3, "saturation {} → {}", sat(&before), sat(&after));
        // a saturation-only map keeps brightness roughly (HSV value is kept in ProPhoto RGB)
        let mean = |img: &Rgb32f| img.data.iter().map(|p| p[0].max(p[1]).max(p[2])).sum::<f32>() / img.data.len() as f32;
        assert!((0.8..1.1).contains(&(mean(&after) / mean(&before))), "{} vs {}", mean(&after), mean(&before));
        let tone = info.camera_tone.expect("the DNG tone curve becomes the camera tone");
        assert!((tone.apply(0.18) - 0.3).abs() < 0.01, "{}", tone.apply(0.18));
        // a look table alone changes the render too (applied after exposure)
        raw.color.profile = ProfileLook {
            look_table: Some(HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 1.0, 0.5]; 2], srgb_value: false }),
            ..Default::default()
        };
        let (dim, _) = load_bytes(&lcc_raw::write_dng(&raw, &Default::default()).unwrap(), 64).unwrap();
        assert!((mean(&dim) / mean(&before) - 0.5).abs() < 0.02, "{} vs {}", mean(&dim), mean(&before));
    }

    /// Corrections used while fitting a DNG's preview must not be baked into its editable source.
    /// The pipeline applies them once from SourceInfo, and a file-defined tone stays authoritative.
    #[test]
    fn dng_preview_corrections_leave_the_render_source_uncorrected() {
        let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        let mut raw = lcc_raw::decode(&plain).unwrap();
        raw.color.profile.tone_curve = lcc_raw::profile::ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.4, 1.0, 1.0]);
        let before = lcc_raw::write_dng(&raw, &Default::default()).unwrap();
        raw.opcodes.list3 = vec![lcc_raw::Opcode::FixVignetteRadial { k: [1.0, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: Default::default() }];
        let corrected = lcc_raw::write_dng(&raw, &Default::default()).unwrap();
        let (before, expected) = load_bytes(&before, 64).unwrap();
        let (after, info) = load_bytes(&corrected, 64).unwrap();
        assert_eq!(before.data, after.data, "lens correction belongs to the pipeline");
        assert!(info.lens.as_ref().is_some_and(|l| l.vignette.is_some()));
        assert_eq!(info.camera_tone, expected.camera_tone, "the file's own tone is preserved");
    }

    /// A camera JPEG made from the corrected scene teaches one tone to the DNG's existing fit.
    /// The source pixels stay uncorrected, including when the file is rotated.
    #[test]
    fn dng_lens_corrected_preview_teaches_one_tone_without_baking_in_the_lens() {
        use lcc_color::{REC2020, SRGB, luminance_2020, transfer::linear_to_srgb};
        use lcc_raw::{Opcode, Orientation};
        let (w, h) = (384usize, 256usize);
        let data = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                let v = 0.02 + 0.2 * (0.5 + 0.5 * (x * 0.045).sin() * (y * 0.06).cos()) + 0.1 * x / w as f32;
                let colour = match (i / w % 2, i % w % 2) {
                    (0, 0) => 1.2,
                    (1, 1) => 0.8,
                    _ => 1.0,
                };
                256 + (v * colour * 15744.0) as u16
            })
            .collect();
        let bytes = crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, None, Default::default());
        let mut raw = lcc_raw::decode(&bytes).unwrap();
        raw.color = lcc_raw::ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(REC2020.from_xyz()), None],
            as_shot_neutral: Some([1.0; 3]),
            ..Default::default()
        };
        let plain = lcc_raw::write_dng(&raw, &Default::default()).unwrap();
        raw.opcodes.list3 = vec![
            Opcode::FixVignetteRadial { k: [0.8, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: Default::default() },
            Opcode::WarpRectilinear { planes: vec![[0.7, 0.2, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() },
        ];
        let t = lcc_raw::color::camera_transform(&raw, lcc_raw::color::as_shot_white_xy(&raw));
        let corrected = raw.develop(lcc_raw::Method::Bilinear).unwrap();
        let to_srgb = REC2020.to_space(&SRGB);
        let pixels: Vec<u8> = corrected
            .data
            .iter()
            .flat_map(|p| {
                let p = t.matrix.apply_f32(std::array::from_fn(|i| p[i] * t.wb[i]));
                let y = luminance_2020(p).max(1e-6);
                let gain = (1.0 - (-3.0 * y).exp()) / y;
                to_srgb.apply_f32(p.map(|v| v * gain)).map(|v| (255.0 * linear_to_srgb(v).clamp(0.0, 1.0)).round() as u8)
            })
            .collect();
        let image = lcc_codecs::EncodeImage::new(w as u32, h as u32, 3, lcc_codecs::Samples::U8(&pixels));
        let jpeg = lcc_codecs::encode_jpeg(&image, 98, lcc_codecs::ChromaSubsampling::S444, &Default::default()).unwrap();
        for orientation in [Orientation::Normal, Orientation::Rotate90] {
            raw.orientation = orientation;
            let mut file = lcc_raw::write_dng(&raw, &Default::default()).unwrap();
            // Append a preview IFD to the little-endian DNG written above.
            let root = u32::from_le_bytes(file[4..8].try_into().unwrap()) as usize;
            let count = u16::from_le_bytes(file[root..root + 2].try_into().unwrap()) as usize;
            let next = root + 2 + 12 * count;
            let start = file.len() as u32;
            file[next..next + 4].copy_from_slice(&start.to_le_bytes());
            let jpeg_at = start + 2 + 4 * 12 + 4;
            file.extend(4u16.to_le_bytes());
            for (tag, value) in [(256u16, w as u32), (257, h as u32), (0x201, jpeg_at), (0x202, jpeg.len() as u32)] {
                file.extend(tag.to_le_bytes());
                file.extend(4u16.to_le_bytes());
                file.extend(1u32.to_le_bytes());
                file.extend(value.to_le_bytes());
            }
            file.extend(0u32.to_le_bytes());
            file.extend(&jpeg);
            let (source, info) = load_bytes(&file, 96).unwrap();
            let tone = info.camera_tone.expect("one DNG look fitted to the lens-corrected preview");
            let target = 1.0 - (-3.0f32 * 0.18).exp();
            assert!((tone.apply(0.18) - target).abs() < 0.04, "one tone: {} vs {target}", tone.apply(0.18));
            let expected = load_bytes(&plain, 96).unwrap().0.into_oriented(orientation);
            assert_eq!(source.data, expected.data, "the editable source is not lens-corrected");
        }
    }

    /// A look fitted to a camera's JPEG, as `camera_preview` makes them: its rows don't sum to one, so the camera's
    /// own white-balanced neutral comes out yellow (blue 12 % low).
    fn yellowing_look() -> lcc_color::Mat3 {
        lcc_color::Mat3([[0.42, 0.548, 0.04], [0.246, 0.728, 0.033], [-0.247, 0.679, 0.447]])
    }

    /// A fitted camera look applied in lanes, on rows that aren't a whole number of them, gives the bits of the
    /// pixel-by-pixel path, awkward pixels (black, negative, huge, NaN, infinite) included.
    #[test]
    fn decoding_keeps_negative_channels_and_zeroes_non_finite_ones() {
        assert_eq!(finite([0.6, 0.05, -0.04]), [0.6, 0.05, -0.04]);
        // +infinity is the brightest a picture can hold (a blown highlight stays bright), NaN and -infinity are 0
        assert_eq!(finite([f32::NAN, -0.1, f32::INFINITY]), [0.0, -0.1, lcc_raster::HALF_MAX]);
        assert_eq!(finite([f32::NEG_INFINITY, f32::INFINITY, 0.0]), [0.0, lcc_raster::HALF_MAX, 0.0]);
    }

    /// The colour model's finite rule is the shared one (`lcc_raster::finite_sample`), for every kind of value it can
    /// meet; and a decode's blown highlight (a channel the colour matrix sends to +infinity) is not turned black.
    #[test]
    fn colour_model_finite_rule_is_the_shared_one() {
        for v in [0.0, -0.0, 0.25, -0.1, 1.0, 65504.0, 1e30, f32::MAX, f32::MIN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            let got = finite([v, 0.5, v]);
            let want = lcc_raster::finite_sample(v);
            assert_eq!(got[0].to_bits(), want.to_bits(), "{v}");
            assert_eq!(got[2].to_bits(), want.to_bits(), "{v}");
            assert_eq!(got[1], 0.5);
        }
        // (an all-positive matrix: a +infinite channel reaches every output channel as +infinity, a blown highlight)
        let matrix = lcc_color::Mat3([[0.6, 0.3, 0.1], [0.2, 0.7, 0.1], [0.1, 0.2, 0.7]]);
        let colour = CameraColourModel { wb: [1.0; 3], matrix, gain: 1.0, tables: None, hue_sat: None };
        let mut img = Rgb32f::from_fn(2, 1, |x, _| if x == 0 { [f32::INFINITY, 0.5, 0.5] } else { [f32::NAN, 0.5, 0.5] });
        colour.apply(&mut img);
        assert_eq!(img.data[0], [lcc_raster::HALF_MAX; 3], "a blown highlight stays the brightest value");
        assert_eq!(img.data[1], [0.0; 3], "NaN is black");
    }

    /// Bilinear at and below 600 px, AHD above: pinned at, below and above the boundary, and for the degenerate edges.
    #[test]
    fn demosaic_method_follows_the_thumbnail_boundary() {
        for (edge, method) in [
            (0, lcc_raw::Method::Bilinear),
            (599, lcc_raw::Method::Bilinear),
            (600, lcc_raw::Method::Bilinear),
            (601, lcc_raw::Method::Ahd),
            (usize::MAX, lcc_raw::Method::Ahd),
        ] {
            assert_eq!(demosaic_method_for(edge, false), method, "max_edge {edge}");
        }
        // process V17's blend: the same boundary, and only above it
        for (edge, method) in [
            (0, lcc_raw::Method::Bilinear),
            (600, lcc_raw::Method::Bilinear),
            (601, lcc_raw::Method::AhdBlend),
            (usize::MAX, lcc_raw::Method::AhdBlend),
        ] {
            assert_eq!(demosaic_method_for(edge, true), method, "blend, max_edge {edge}");
        }
    }

    /// Dark sensor noise through a saturating camera matrix (a NIKON D780 profile's) averages to a neutral colour: the
    /// per-channel clamp at zero decoding had kept red's and blue's wider positive halves and turned it magenta.
    #[test]
    fn dark_noise_through_a_saturating_matrix_stays_neutral() {
        let matrix = lcc_color::Mat3([[3.48, -2.41, -0.06], [-0.41, 1.57, -0.16], [0.32, -1.86, 2.58]]);
        let colour = CameraColourModel { wb: [1.0; 3], matrix, gain: 1.0, tables: None, hue_sat: None };
        // a grey 0.002 above black with ±0.004 of noise per channel (a deterministic sequence)
        let mut state = 12345u32;
        let mut noise = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / (1u32 << 24) as f32 * 0.008 - 0.004
        };
        let mut img = Rgb32f::new(200, 200);
        for p in img.data.iter_mut() {
            *p = [0.002 + noise(), 0.002 + noise(), 0.002 + noise()];
        }
        colour.apply(&mut img);
        let mut mean = [0.0f64; 3];
        for p in &img.data {
            for (m, v) in mean.iter_mut().zip(p) {
                *m += f64::from(*v);
            }
        }
        let (hi, lo) = (mean[0].max(mean[1]).max(mean[2]), mean[0].min(mean[1]).min(mean[2]));
        assert!(lo > 0.0 && hi / lo < 1.2, "mean {mean:?} is tinted");
    }

    #[test]
    fn camera_look_in_lanes_matches_pixel_by_pixel() {
        let data = (0..72 * 5 * 5).map(|i| [((i * 37) % 61) as f32 - 30.0, 0.6 + ((i * 11) % 13) as f32 / 13.0, 1.0]).collect();
        let table = lcc_raw::profile::HsvTable { hue_divisions: 72, sat_divisions: 5, val_divisions: 5, data, srgb_value: true };
        let hue_sat = crate::camera_preview::HueSat::new(&table).unwrap();
        let colour = CameraColourModel { wb: [2.1, 1.0, 1.5], matrix: yellowing_look(), gain: 1.3, tables: None, hue_sat: Some(&hue_sat) };
        let special = [0.0, -0.0, -0.01, 1e-30, 0.3, 1.0, 5.0, 1e30, f32::INFINITY, f32::NAN];
        let img = Rgb32f::from_fn(37, 5, |x, y| {
            let k = y * 37 + x;
            if k % 5 == 0 {
                [special[k % 10], special[k / 10 % 10], special[k / 100 % 10]]
            } else {
                [(x as f32 * 0.37).sin().abs(), ((x + y) as f32 * 0.11).cos().abs(), y as f32 / 4.0 - 0.05]
            }
        });
        let mut lanes = img.clone();
        colour.apply(&mut lanes);
        let m = colour.matrix.to_f32();
        for (p, got) in img.data.iter().zip(&lanes.data) {
            assert_eq!(got.map(f32::to_bits), colour.pixel(&m, *p).map(f32::to_bits), "{p:?}");
        }
    }

    #[test]
    fn clipped_white_renders_neutral_through_the_colour_model() {
        use lcc_color::{LUMA_2020, Mat3};
        let look = yellowing_look();
        let white = clipped_white(&look);
        let out = look.apply(white.map(f64::from));
        assert!(out.iter().all(|v| (v - out[1]).abs() < 1e-5), "{white:?} renders {out:?}");
        let luma = |c: [f64; 3]| (0..3).map(|i| c[i] * f64::from(LUMA_2020[i])).sum::<f64>();
        assert!((luma(out) - luma(look.apply([1.0; 3]))).abs() < 1e-5, "as bright as the camera's neutral");
        assert_eq!(clipped_white(&Mat3::IDENTITY), [1.0; 3]);
        // a model that can't be inverted, or only just, keeps the camera's neutral
        assert_eq!(clipped_white(&Mat3([[1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]])), [1.0; 3]);
        assert_eq!(clipped_white(&Mat3([[1.0, 1.0, 0.0], [1.0, 1.0 + 1e-8, 0.0], [0.0, 0.0, 1.0]])), [1.0; 3]);
        // so does one whose white would overflow the rebuilt highlights (2.5e38 in red here)
        assert_eq!(clipped_white(&Mat3([[3e-39, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])), [1.0; 3]);
        // or move the camera's neutral implausibly far
        assert_eq!(clipped_white(&Mat3([[0.1, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])), [1.0; 3]);
        // what it answers renders neutral through the f32 matrix, and fully clipped highlights stay finite
        for model in [look, Mat3([[1.9, -0.7, -0.2], [-0.3, 1.4, -0.1], [0.0, -0.4, 1.4]])] {
            let w = clipped_white(&model);
            let m = model.to_f32();
            let out: [f32; 3] = std::array::from_fn(|i| m[i][0] * w[0] + m[i][1] * w[1] + m[i][2] * w[2]);
            assert!(out.iter().all(|v| (v - out[1]).abs() <= 1e-3 * out[1]), "{w:?} renders {out:?}");
            let colour = CameraColourModel { wb: [2.5, 1.0, 1.6], matrix: model, gain: 1.0, tables: None, hue_sat: None };
            let mut img = Rgb32f::filled(4, 4, [1.0; 3]);
            colour.rebuild_highlights(&mut img, Default::default());
            colour.apply(&mut img);
            assert!(img.data.iter().flatten().all(|v| v.is_finite()), "{:?}", img.get(0, 0));
        }
    }

    /// Issue #523: fully clipped highlights are neutral in the white-balanced camera RGB, but a colour model that
    /// doesn't map that neutral to neutral tinted them. The tone map's roll-off to white hid the tint at Neutral;
    /// Highlights -100, or the issue's edit (Exposure -0.88, Highlights -75…), showed it. Highlights ease off towards
    /// white (issue #1371), so the clipped light may stay white; what must hold is that it is neutral.
    #[test]
    fn clipped_highlights_stay_neutral_when_darkened() {
        use lcc_pipeline::{RenderRequest, render};
        let wb = [2.4f32, 1.0, 1.6];
        let colour = CameraColourModel { wb, matrix: yellowing_look(), gain: 1.0, tables: None, hue_sat: None };
        // a grey wall (camera neutral) with a fully clipped light and a light clipped in green only
        let mut img = Rgb32f::from_fn(96, 64, |x, y| {
            let d = |cx: f32| ((x as f32 - cx).powi(2) + (y as f32 - 32.0).powi(2)).sqrt();
            if d(28.0) < 14.0 {
                [1.0; 3]
            } else if d(70.0) < 12.0 {
                [0.6 / wb[0], 1.0, 0.7 / wb[2]]
            } else {
                [0.3 / wb[0], 0.3, 0.3 / wb[2]]
            }
        });
        colour.rebuild_highlights(&mut img, Default::default());
        colour.apply(&mut img);
        let info = SourceInfo { raw: true, ..Default::default() };
        let mut issue = lcc_develop::DevelopSettings::default();
        let l = &mut issue.light;
        (l.exposure, l.contrast, l.highlights, l.shadows, l.whites, l.blacks) = (-0.88, 5.0, -75.0, 52.0, 6.0, -37.0);
        let mut h100 = lcc_develop::DevelopSettings::default();
        h100.light.highlights = -100.0;
        for (name, s) in [("Highlights -100", h100), ("#523's edit", issue)] {
            let out = render(&img, &info, &s, &RenderRequest::fit(96, 64)).image;
            let p = out.get(28, 32);
            let spread = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
            assert!(spread <= 1, "{name}: clipped light {p:?} is not neutral");
        }
    }

    /// A smooth pink gradient (`[0.9k, k, 0.8k]` in the sensor, k from 0.8 to 1.35, white balance `[2.5, 1, 1.6]`)
    /// through the point where green clips, 1600 px long, in `rows` of a 1600 × `height` picture that is otherwise
    /// near black, rebuilt and rendered at Exposure -2. Returns the rendered colour of the middle row's last
    /// unclipped pixel and the next two, and the largest step between neighbouring pixels along that row.
    fn darkened_ramp(rows: std::ops::Range<usize>, height: usize) -> ([[u8; 4]; 3], u8) {
        use lcc_pipeline::{RenderRequest, render};
        let wb = [2.5f32, 1.0, 1.6];
        let colour = CameraColourModel { wb, matrix: lcc_color::Mat3::IDENTITY, gain: 1.0, tables: None, hue_sat: None };
        let w = 1600usize;
        let k = |x: usize| 0.8 + 0.55 * x as f32 / (w - 1) as f32;
        let sensor =
            Rgb32f::from_fn(w, height, |x, y| if rows.contains(&y) { [0.9 * k(x), k(x), 0.8 * k(x)].map(|v| v.min(1.0)) } else { [0.01; 3] });
        let y = (rows.start + rows.end) / 2;
        let first = (0..w).find(|&x| sensor.get(x, y)[1] >= HIGHLIGHT_CLIP).unwrap();
        let mut img = sensor.clone();
        colour.rebuild_highlights(&mut img, Default::default());
        colour.apply(&mut img);
        let mut s = lcc_develop::DevelopSettings::default();
        s.light.exposure = -2.0;
        let out = render(&img, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, height)).image;
        let step = |x: usize| {
            let (a, b) = (out.get(x - 1, y), out.get(x, y));
            (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0)
        };
        ([out.get(first - 1, y), out.get(first, y), out.get(first + 1, y)], (1..w).map(step).max().unwrap_or(0))
    }

    /// The darkened pink gradient carries on across the point where green clips: before the fix the fade towards
    /// the clipped neutral, driven by how close the other channels were to their clip, made a step of 37 levels
    /// there.
    #[test]
    fn rendered_colour_is_continuous_where_the_first_channel_clips() {
        let ([a, b, c], worst) = darkened_ramp(0..16, 16);
        let step = |p: [u8; 4], q: [u8; 4]| (0..3).map(|i| p[i].abs_diff(q[i])).max().unwrap_or(0);
        assert!(step(a, b) <= 1 && step(b, c) <= 1, "at the first clip: {a:?} {b:?} {c:?}");
        assert!(worst <= 3, "largest step between neighbouring pixels: {worst} levels");
    }

    /// The same gradient as a thin bright line on near black: every pixel of it is next to a strong edge, so there
    /// is no reliable colour around it. It still carries on across the first clip, however thin the line and however
    /// much dark background there is (a 4-row line on 32 rows used to jump from [225, 126, 153] to [198, 177, 163];
    /// on 512 rows, from [225, 126, 153] to [218, 145, 151]).
    #[test]
    fn rendered_thin_line_is_continuous_where_the_first_channel_clips() {
        let step = |p: [u8; 4], q: [u8; 4]| (0..3).map(|i| p[i].abs_diff(q[i])).max().unwrap_or(0);
        for height in [32usize, 128, 512, 1024] {
            for width in [1usize, 2, 4, 16] {
                let top = (height - width) / 2;
                let ([a, b, c], worst) = darkened_ramp(top..top + width, height);
                let case = format!("{width} rows of {height}");
                assert!(step(a, b) <= 1 && step(b, c) <= 1, "{case}, at the first clip: {a:?} {b:?} {c:?}");
                assert!(worst <= 3, "{case}: largest step between neighbouring pixels {worst} levels");
            }
        }
    }

    /// A band clipped in green whose red rises through its own clip from left to right (sensor `[0.985 + 0.01 t, 1,
    /// 0.8]`, t from 0 to 1 across 320 px), `band` rows at the bottom of the picture, below `strip` rows of a pale
    /// surface just under the clip (`[0.4, 0.95, 0.8]`: the band's rim, of another colour) and above those `top` rows
    /// of a strongly coloured reliable surface (`[0.8, 0.35, 0.3]`). Rebuilt and rendered at Exposure -2: the
    /// rendered colour on either side of where red clips on the band's middle row, and the largest step between
    /// neighbouring pixels along that row.
    fn second_clip(top: usize, strip: usize, band: usize) -> ([[u8; 4]; 2], u8) {
        use lcc_pipeline::{RenderRequest, render};
        let wb = [2.5f32, 1.0, 1.6];
        let colour = CameraColourModel { wb, matrix: lcc_color::Mat3::IDENTITY, gain: 1.0, tables: None, hue_sat: None };
        let (w, h) = (320usize, top + strip + band);
        let sensor = Rgb32f::from_fn(w, h, |x, y| {
            if y < top {
                [0.8, 0.35, 0.3]
            } else if y < top + strip {
                [0.4, 0.95, 0.8]
            } else {
                [0.985 + 0.01 * x as f32 / (w - 1) as f32, 1.0, 0.8]
            }
        });
        let y = top + strip + band / 2;
        let at = (0..w).find(|&x| sensor.get(x, y)[0] >= HIGHLIGHT_CLIP).unwrap();
        let mut img = sensor.clone();
        colour.rebuild_highlights(&mut img, Default::default());
        colour.apply(&mut img);
        let mut s = lcc_develop::DevelopSettings::default();
        s.light.exposure = -2.0;
        let out = render(&img, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h)).image;
        let step = |x: usize| {
            let (a, b) = (out.get(x - 1, y), out.get(x, y));
            (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0)
        };
        ([out.get(at - 1, y), out.get(at, y)], (1..w).map(step).max().unwrap_or(0))
    }

    /// Where a second channel clips within reach of the surface's own rim, the rebuilt colour carries on too. The
    /// rim's comparison with the pixel used to drop each clipped channel, so a rim far from the pixel in red suddenly
    /// matched it once red clipped (80 rows of colour, 16 of rim and 32 of band: [237, 124, 153] then
    /// [205, 181, 168]); and a channel about to clip counted as an uncapped floor that was capped once it clipped
    /// (without the coloured surface: [198, 195, 178] then [205, 181, 168]).
    #[test]
    fn rendered_colour_is_continuous_where_a_second_channel_clips() {
        for (top, strip, band) in [(80, 16, 32), (0, 16, 32), (80, 16, 4), (200, 4, 8), (16, 64, 16), (8, 32, 24)] {
            let ([a, b], worst) = second_clip(top, strip, band);
            let case = format!("{top} rows of colour, {strip} of rim, {band} of band");
            let step = (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0);
            assert!(step <= 1, "{case}: {a:?} then {b:?} where red clips");
            assert!(worst <= 3, "{case}: largest step between neighbouring pixels {worst} levels");
        }
    }

    /// Issue #523 on a public ILCE-7RM4 raw (raw.pixls.us, CC0; skipped without the corpus): a dusk sky clipped in
    /// green behind a poplar. Its rebuilt colour used to come from the tree's foliage and lens fringes, a green halo
    /// on one side of the tree and a magenta one on the other (Highlights -100 or the issue's edit show them).
    #[test]
    fn corpus_clipped_sky_beside_a_tree_has_no_coloured_halo() {
        let dir = lcc_brand::env_os("CORPUS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
            .join("raw");
        let Ok(bytes) = std::fs::read(dir.join("arw-sony-a7rm4-14bit-compressed.arw")) else {
            lcc_testkit::skip!(Corpus, "{} absent", dir.display());
            return;
        };
        let (img, _) = load_bytes(&bytes, 1600).unwrap();
        let (w, h) = (img.width, img.height);
        let lum = |p: [f32; 3]| lcc_color::luminance_2020(p);
        let chroma = |p: [f32; 3]| {
            let s = (p[0] + p[1] + p[2]).max(1e-6);
            [p[0] / s, p[2] / s]
        };
        // the poplar stands at about 30 % of the width, its top 25 to 34 % down the frame
        let px = |f: f32, n: usize| (f * n as f32) as usize;
        let (mut near, mut far) = ([[0f64; 2]; 2], [[0f64; 2]; 2]);
        let mut rows = 0;
        for y in px(0.24, h)..px(0.34, h) {
            let row = &img.data[y * w..(y + 1) * w];
            let sky = lum(row[px(0.2, w)]);
            let dark: Vec<usize> = (px(0.25, w)..px(0.35, w)).filter(|&x| lum(row[x]) < 0.5 * sky).collect();
            let (Some(&left), Some(&right)) = (dark.first(), dark.last()) else { continue };
            let k = w as f32 / 6000.0;
            let mean = |a: usize, b: usize| {
                let n = (b - a) as f64;
                (a..b).map(|x| chroma(row[x])).fold([0f64; 2], |s, c| [s[0] + c[0] as f64 / n, s[1] + c[1] as f64 / n])
            };
            let (n0, n1, f0, f1) = (px(8.0 / 6000.0, w).max(2), px(40.0 / 6000.0, w), (200.0 * k) as usize, (320.0 * k) as usize);
            for (side, (n, f)) in
                [(mean(left - n1, left - n0), mean(left - f1, left - f0)), (mean(right + n0, right + n1), mean(right + f0, right + f1))]
                    .into_iter()
                    .enumerate()
            {
                for c in 0..2 {
                    near[side][c] += n[c];
                    far[side][c] += f[c];
                }
            }
            rows += 1;
        }
        assert!(rows > 50, "the tree was not found ({rows} rows)");
        for side in 0..2 {
            let d = (0..2).map(|c| ((near[side][c] - far[side][c]) / rows as f64).abs()).fold(0.0, f64::max);
            assert!(d < 0.004, "{} of the tree the clipped sky's chromaticity is off by {d:.4}", ["left", "right"][side]);
        }
    }

    /// A Lightroom merge (a LinearRaw DNG keeping a reduced copy of its raw image): its grid thumbnail develops the
    /// copy, but an export never does, whatever its size, and not from the thumbnail's source in memory either. The
    /// copy's samples are much brighter than the image's here, so a picture says which one it came from.
    #[test]
    fn exports_never_develop_a_dngs_reduced_copy() {
        use lcc_tiff::tags::{self as t, photometric};
        use lcc_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};
        use serde_json::json;
        let linear = |subfile: u32, w: u32, h: u32, sample: u16| {
            let mut ifd = IfdBuilder::new();
            ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![subfile]));
            ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
            ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
            ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16, 16, 16]));
            ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
            ifd.set(t::PHOTOMETRIC, Value::Short(vec![photometric::LINEAR_RAW]));
            ifd.set(t::COMPRESSION, Value::Short(vec![1]));
            ifd.set(t::WHITE_LEVEL, Value::Long(vec![32768]));
            ifd.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![sample.to_le_bytes().repeat((w * h * 3) as usize)] });
            ifd
        };
        // (the copy must cover a thumbnail source's 512 px)
        let (w, h) = (1200u32, 600u32);
        let mut main = linear(0, w, h, 1500);
        main.set(t::DEFAULT_CROP_ORIGIN, Value::Long(vec![4, 2]));
        main.set(t::DEFAULT_CROP_SIZE, Value::Long(vec![w - 8, h - 4]));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
        ifd0.set(t::DNG_VERSION, Value::Byte(vec![1, 7, 0, 0]));
        ifd0.set(t::MAKE, Value::Ascii("DJI".into()));
        ifd0.set(t::COLOR_MATRIX_1, Value::SRational(vec![(1, 1), (0, 1), (0, 1), (0, 1), (1, 1), (0, 1), (0, 1), (0, 1), (1, 1)]));
        ifd0.set(t::CALIBRATION_ILLUMINANT_1, Value::Short(vec![21]));
        ifd0.set(t::PHOTOMETRIC, Value::Short(vec![photometric::RGB]));
        ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![4]));
        ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![2]));
        ifd0.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
        ifd0.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
        ifd0.set(t::COMPRESSION, Value::Short(vec![1]));
        ifd0.set_image(ImageData::Strips { rows_per_strip: 2, strips: vec![vec![128; 24]] });
        ifd0.add_sub_ifd(main);
        ifd0.add_sub_ifd(linear(1, w / 2, h / 2, 24000));
        let bytes = TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap();
        let g = |img: &Rgb32f| img.data.iter().map(|p| p[1] as f64).sum::<f64>() / img.data.len().max(1) as f64;
        let mean = |img: &lcc_raster::Rgba8| img.data.iter().map(|p| p[1] as f64).sum::<f64>() / img.data.len().max(1) as f64;

        // the loaders: only the thumbnail's develops the copy, and only when it covers the size
        let (copy, _, used) = load_vec_reduced(bytes.clone(), 512, LoadOptions::default()).unwrap();
        assert!(used, "a thumbnail develops the copy");
        assert!(!load_vec_reduced(bytes.clone(), 1024, LoadOptions::default()).unwrap().2, "no copy covers 1024 px");
        let (full, _) = load_vec(bytes.clone(), 512).unwrap();
        assert!(g(&copy) > 4.0 * g(&full), "the fixture's copy is much brighter: {} vs {}", g(&copy), g(&full));

        let dir = std::env::temp_dir().join(format!("lc-reduced-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("merge-pano.dng");
        std::fs::write(&path, &bytes).unwrap();
        let mut s = crate::Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        let (space, depth) = (lcc_pipeline::OutputSpace::Srgb, lcc_pipeline::OutputDepth::U8);
        // an export at a thumbnail's size, before any thumbnail
        assert_eq!(s.export_job(id, 64, 64, space, depth).unwrap().level, crate::media::SourceLevel::Thumb);
        let export = mean(&s.render_export(id, 64, 64, space, depth).unwrap().image);
        // the thumbnail develops the copy and its source stays in memory…
        s.media.clear_sources();
        let thumb = s.thumb_job(id, 64).unwrap().run();
        assert!(thumb.loaded.as_ref().is_some_and(|l| l.reduced));
        let thumb_mean = mean(&thumb.rendered.as_ref().unwrap().image);
        s.accept(&thumb);
        assert!(thumb_mean > export + 20.0, "the thumbnail shows the copy: {thumb_mean} vs {export}");
        // …and an export after it still reads the full image
        let job = s.export_job(id, 64, 64, space, depth).unwrap();
        assert!(matches!(&job.source, crate::media::SourceRef::File { reduced: None, .. }), "the file, not the copy");
        let again = mean(&s.render_export(id, 64, 64, space, depth).unwrap().image);
        assert!((again - export).abs() < 1.0, "{again} vs {export}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// iPhone ProRAW-style semantic masks drive the Sky mask: Apple's sky matte (here the right
    /// half of the sensor, i.e. the bottom of the photo once turned 90° clockwise — where the sky
    /// heuristic would never look) is used; a matte with an unknown name is ignored.
    #[test]
    fn dng_sky_matte_drives_the_sky_mask() {
        use lcc_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
        use lcc_pipeline::{RenderRequest, render};
        use lcc_tiff::tags::{self as t, photometric};
        use lcc_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};
        let (w, h) = (16u32, 8u32);
        let image = |ifd: &mut IfdBuilder, w: u32, h: u32, cpp: u16, bits: u16, data: Vec<u8>| {
            ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
            ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
            ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![bits; cpp as usize]));
            ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![cpp]));
            ifd.set(t::COMPRESSION, Value::Short(vec![1]));
            ifd.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![data] });
        };
        let mut raw = IfdBuilder::new();
        raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
        raw.set(t::PHOTOMETRIC, Value::Short(vec![photometric::LINEAR_RAW]));
        image(&mut raw, w, h, 3, 16, 12000u16.to_le_bytes().repeat((w * h * 3) as usize));
        let matte = |name: &str, right: bool| {
            let mut m = IfdBuilder::new();
            m.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![t::SUBFILE_SEMANTIC_MASK]));
            m.set(t::PHOTOMETRIC, Value::Short(vec![photometric::MASK]));
            m.set(t::SEMANTIC_NAME, Value::Ascii(name.into()));
            image(&mut m, w / 2, h / 2, 1, 8, (0..w / 2 * h / 2).map(|i| if (i % (w / 2) >= w / 4) == right { 255 } else { 0 }).collect());
            m
        };
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
        ifd0.set(t::DNG_VERSION, Value::Byte(vec![1, 6, 0, 0]));
        ifd0.set(t::MAKE, Value::Ascii("Apple".into()));
        ifd0.set(t::ORIENTATION, Value::Short(vec![6]));
        ifd0.set(t::COLOR_MATRIX_1, Value::SRational(vec![(1, 1), (0, 1), (0, 1), (0, 1), (1, 1), (0, 1), (0, 1), (0, 1), (1, 1)]));
        ifd0.set(t::CALIBRATION_ILLUMINANT_1, Value::Short(vec![21]));
        ifd0.set(t::PHOTOMETRIC, Value::Short(vec![photometric::RGB]));
        image(&mut ifd0, 4, 2, 3, 8, vec![128; 24]);
        ifd0.add_sub_ifd(raw);
        ifd0.add_sub_ifd(matte("urn:com:apple:photo:2020:aux:semanticskymatte", true));
        ifd0.add_sub_ifd(matte("urn:com:apple:photo:2020:aux:semanticsomethingelse", false));
        let bytes = TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap();

        let (img, info) = load_bytes(&bytes, 64).unwrap();
        assert_eq!((img.width, img.height), (8, 16));
        assert!(info.mattes.is_some());
        let sky = Mask {
            components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Sky }],
            adjust: LocalAdjustments { exposure: -3.0, ..Default::default() },
            ..Default::default()
        };
        let s = DevelopSettings { masks: vec![sky], ..Default::default() };
        let req = RenderRequest::fit(8, 16);
        let green = |s: &DevelopSettings, info: &SourceInfo, y: usize| render(&img, info, s, &req).image.get(4, y)[1] as i32;
        let plain = DevelopSettings::default();
        assert_eq!(green(&s, &info, 2), green(&plain, &info, 2), "no sky at the top");
        assert!(green(&s, &info, 13) + 40 < green(&plain, &info, 13), "the sky at the bottom is darkened");
        // without the matte the photo's own analysis decides (a flat grey frame has no sky
        // edge to find; it never darkens the bottom like the matte)
        let heuristic = SourceInfo { mattes: None, ..info.clone() };
        assert!(green(&s, &heuristic, 13) > green(&s, &info, 13) + 20);
    }

    /// A DNG's white balance is re-evaluated through its own colour model: the decoder hands the
    /// pipeline the file's colour tags (without the profile look, applied at load) and the white
    /// the pixels were developed for, and a custom white balance renders a neutral differently
    /// from the Bradford adaptation it replaces.
    #[test]
    fn dng_white_balance_uses_the_camera_colour_model() {
        use lcc_pipeline::{RenderRequest, render};
        let dng = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        let raw = lcc_raw::decode(&dng).unwrap();
        let (img, info) = load_bytes(&dng, 64).unwrap();
        let cc = info.camera_color.as_ref().expect("a DNG with a colour matrix");
        assert_eq!(cc.developed_for, lcc_raw::color::as_shot_white_xy(&raw));
        assert!(cc.tags.profile.is_empty());
        assert_eq!(cc.tags.color_matrix, raw.color.color_matrix);
        let mut s = lcc_develop::DevelopSettings::default();
        (s.wb.mode, s.wb.temp, s.wb.tint) = (lcc_develop::WbMode::Custom, 3000.0, 20.0);
        let req = RenderRequest::fit(32, 32);
        let camera = render(&img, &info, &s, &req).image;
        let adapted = render(&img, &SourceInfo { camera_color: None, ..info.clone() }, &s, &req).image;
        assert_ne!(camera.data, adapted.data);
    }

    /// Apple ProRAW: like Lightroom Classic, the default render ignores the file's
    /// `ProfileGainTableMap` (Apple's local tone mapping); a map that would double every pixel
    /// changes nothing.
    #[test]
    fn dng_gain_table_map_is_not_rendered() {
        use lcc_raw::gaintable::GainTableMap;
        let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        let mut raw = lcc_raw::decode(&plain).unwrap();
        let (before, _) = load_bytes(&lcc_raw::write_dng(&raw, &Default::default()).unwrap(), 64).unwrap();
        raw.color.profile.gain_table_map = Some(GainTableMap {
            points_v: 1,
            points_h: 1,
            points_n: 1,
            spacing_v: 1.0,
            spacing_h: 1.0,
            origin_v: 0.0,
            origin_h: 0.0,
            weights: [0.2, 0.2, 0.2, 0.2, 0.2],
            gamma: 1.0,
            gains: vec![2.0],
        });
        let with_map = lcc_raw::write_dng(&raw, &Default::default()).unwrap();
        assert!(lcc_raw::decode(&with_map).unwrap().color.profile.gain_table_map.is_some(), "the map is kept");
        let (after, _) = load_bytes(&with_map, 64).unwrap();
        assert_eq!(before.data, after.data);
    }

    /// The Profile option "Camera local tone mapping" renders the map by position (in the raw's
    /// active area, whatever the photo's orientation), and only when it's on.
    #[test]
    fn dng_gain_table_map_renders_when_asked() {
        use lcc_pipeline::{RenderRequest, render};
        use lcc_raw::gaintable::GainTableMap;
        let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        let mut raw = lcc_raw::decode(&plain).unwrap();
        // ×1 at the active area's left edge rising to ×4 at its right edge, whatever the colour
        raw.color.profile.gain_table_map = Some(GainTableMap {
            points_v: 1,
            points_h: 2,
            points_n: 1,
            spacing_v: 1.0,
            spacing_h: 1.0,
            origin_v: 0.0,
            origin_h: 0.0,
            weights: [1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 0.0, 0.0],
            gamma: 1.0,
            gains: vec![1.0, 4.0],
        });
        let with_map = lcc_raw::write_dng(&raw, &Default::default()).unwrap();
        let (img, info) = load_bytes(&with_map, 64).unwrap();
        let (_, plain_info) = load_bytes(&plain, 64).unwrap();
        assert!(info.local_tone.is_some() && plain_info.local_tone.is_none());
        let req = RenderRequest::fit(64, 64);
        // (process V8: V17 lifts bright tones under a negative Exposure, `negev_lift`, which would bend the plain
        // render's columns this test compares)
        let mut s = lcc_develop::DevelopSettings { process: lcc_develop::Process::V8.version(), ..Default::default() };
        // (darker, so that ×4 never reaches white)
        s.light.exposure = -3.0;
        let off = render(&img, &info, &s, &req).image;
        assert_eq!(off.data, render(&img, &plain_info, &s, &req).image.data, "off: the map changes nothing");
        s.profile.camera_local_tone = true;
        assert!(s.to_json().to_string().contains("camera_local_tone"), "the option is part of the settings (and their hash)");
        let on = render(&img, &info, &s, &req).image;
        // brightness gained, per column: none at the left edge, most at the right
        let column = |im: &lcc_raster::Rgba8, x: usize| (0..im.height).map(|y| im.data[y * im.width + x][1] as f32).sum::<f32>();
        let gain = |x: usize| column(&on, x) / column(&off, x).max(1.0);
        let last = on.width - 1;
        assert!((gain(0) - 1.0).abs() < 0.08, "left ×{}", gain(0));
        assert!(gain(last) > 1.4 && gain(last) > gain(last / 2) && gain(last / 2) > gain(0), "{} {} {}", gain(0), gain(last / 2), gain(last));
        // the photo turned upside down: the map follows the raw, so the brightened side swaps
        s.orientation = lcc_geom::Orientation::Rotate180;
        s.profile.camera_local_tone = false;
        let off = render(&img, &info, &s, &req).image;
        s.profile.camera_local_tone = true;
        let on = render(&img, &info, &s, &req).image;
        let gain = |x: usize| column(&on, x) / column(&off, x).max(1.0);
        assert!(gain(0) > 1.4 && (gain(last) - 1.0).abs() < 0.08, "rotated: {} … {}", gain(0), gain(last));
        // a rendered (non-raw) source never gets it
        let jpeg = SourceInfo { raw: false, ..info.clone() };
        assert!(!lcc_pipeline::local_tone::enabled(&jpeg, &s));
    }

    #[test]
    fn unsupported_raw_falls_back_to_embedded_preview() {
        let b = cr3_with_preview(48, 32);
        let p = probe_bytes("x.cr3", &b).unwrap();
        assert_eq!((p.width, p.height, p.kind, p.format.as_str()), (48, 32, MediaKind::Raw, "CR3"));
        let (img, src) = load_bytes(&b, 24).unwrap();
        assert_eq!((img.width, img.height), (24, 16));
        assert!(!src.raw);
        // no preview at all: a clear error, not a panic
        assert!(load_bytes(b"\0\0\0\x18ftypcrx \0\0\0\x01", 24).is_err());
    }

    /// Issue #10: a raw variant we can't decode imports as "preview only" with the decoder's
    /// reason, is rendered as the rendered JPEG it is (not as raw), says so to agents, survives a
    /// library reopen, and Reload / Relink clear it once the file decodes (undoably).
    /// An import notes where each photo's lens record came from, so the Optics panel knows without guessing.
    #[test]
    fn import_records_whether_the_lens_correction_is_the_files_own() {
        for from_file in [true, false] {
            let dir = std::env::temp_dir().join(format!("lcc-lens-source-{from_file}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("a.NEF"), b"raw").unwrap();
            let mut s = crate::Session::new().with_fs();
            s.media.file_probe = Some(std::sync::Arc::new(move |_| {
                Ok(crate::media::ProbeInfo {
                    format: "NEF".into(),
                    kind: lcc_catalog::MediaKind::Raw,
                    width: 20,
                    height: 10,
                    content_hash: Some("h".into()),
                    embedded_lens: Some(lcc_develop::EmbeddedLens { warp: Some(Default::default()), ..Default::default() }),
                    lens_from_file: from_file,
                    ..Default::default()
                })
            }));
            s.execute("library.import", &serde_json::json!({"paths": [dir.join("a.NEF").to_string_lossy()]})).unwrap();
            let id = s.catalog.photos().next().unwrap().id;
            assert_eq!(s.lens_from_file.get(&id), Some(&from_file));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn unsupported_raw_imports_as_preview_only_and_survives_reopen() {
        use serde_json::json;
        let dir = std::env::temp_dir().join(format!("lc-preview-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (lib, files) = (dir.join("lib"), dir.join("files"));
        std::fs::create_dir_all(&files).unwrap();
        let path = files.join("DSC_0001.cr3");
        std::fs::write(&path, cr3_with_preview(96, 64)).unwrap();
        let mut s = crate::Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        // the import review already says so
        let scan = s.execute("library.importPreview", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        assert!(scan["candidates"][0]["previewOnly"].as_str().is_some_and(|w| !w.is_empty()), "{scan}");
        let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        let p = s.catalog.photo(id).unwrap().clone();
        let why = p.preview_only.clone().expect("marked preview only");
        assert!(why.to_uppercase().contains("CR3"), "the decoder's reason: {why}");
        // stamped with the version that decided it, so a later version rechecks it (#662)
        assert_eq!(p.preview_checked, lcc_catalog::APP_VERSION);
        assert!(!p.preview_only_stale());
        assert_eq!(p.kind, MediaKind::Raw, "still a raw file (filters, Convert to DNG…)");
        assert!(!p.develops_raw());
        // rendered like the JPEG it is: relative white balance, display tone curve, no raw defaults
        assert_eq!(SourceInfo { native_long: None, identity: None, ..crate::media::source_info(&p) }, SourceInfo::default());
        // (new photos start with Constrain Crop on, which is not an edit)
        assert!(p.develop.is_unedited() && p.develop.geometry.constrain_crop, "{:?}", p.develop);
        assert!(s.render_job(id, 48, 48, false, true).unwrap().run().rendered.is_ok());
        // agents see it
        let q = s.execute("catalog.query", &json!({"filter": {}})).unwrap();
        assert_eq!(q["photos"][0]["previewOnly"], json!(why), "{q}");
        assert_eq!(q["photos"][0]["path"], json!(path.to_string_lossy()), "the result names the file: {q}");
        let i = s.execute("photo.inspect", &json!({"id": id.0})).unwrap();
        assert_eq!(i["preview_only"], json!(why), "{i}");
        // a library reopen keeps it
        s.persist().unwrap();
        drop(s);
        let mut s = crate::Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().preview_only.as_deref(), Some(why.as_str()));
        assert_eq!(s.catalog.photo(id).unwrap().preview_checked, lcc_catalog::APP_VERSION);
        // the file decodes now (here: replaced by a DNG): Reload clears it, undo brings it back
        std::fs::write(&path, crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata::default())).unwrap();
        let r = s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(r["reloaded"], json!([id.0]), "{r}");
        assert!(s.catalog.photo(id).unwrap().develops_raw());
        assert_eq!(s.catalog.photo(id).unwrap().preview_checked, "", "the stamp goes with the flag");
        assert!(crate::media::source_info(s.catalog.photo(id).unwrap()).raw);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().preview_only.as_deref(), Some(why.as_str()));
        assert_eq!(s.catalog.photo(id).unwrap().preview_checked, lcc_catalog::APP_VERSION);
        // relinking to a file that decodes clears it too
        let dng = files.join("DSC_0001.dng");
        std::fs::write(&dng, crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata::default())).unwrap();
        s.execute("photo.relink", &json!({"id": id.0, "path": dng.to_string_lossy()})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().preview_only, None);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A raw whose TIFF shell holds only a small RGB image (IFD0) next to a private block, as Exif
    /// declares a picture 25x its size.
    fn tiff_shell(w: u32, h: u32, shell: bool) -> Vec<u8> {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
        ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
        ifd0.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
        ifd0.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
        ifd0.set(t::PHOTOMETRIC, Value::Short(vec![2]));
        ifd0.set(t::COMPRESSION, Value::Short(vec![1]));
        let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
        ifd0.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![px] });
        ifd0.set_child(
            t::EXIF_IFD,
            IfdBuilder::new().with(t::PIXEL_X_DIMENSION, Value::Long(vec![w * 25])).with(t::PIXEL_Y_DIMENSION, Value::Long(vec![h * 25])),
        );
        let mut b = TiffWriter::default().write(&[ifd0]).unwrap();
        if shell {
            b.extend(std::iter::repeat_n(0x5au8, (w * h * 625 / 8) as usize + 100));
        }
        b
    }

    /// A TIFF raw whose only image is a small thumbnail used to open as a plain image of that size
    /// ("a 150 MP file renders 296x220"), with nothing saying so. Now it is recognised as a raw we can't
    /// decode: preview only, with the reason, still showing that image.
    #[test]
    fn thumbnail_only_tiff_raw_is_preview_only_not_a_plain_image() {
        let b = tiff_shell(24, 16, true);
        let p = probe_bytes("IMG_0001.IIQ", &b).unwrap();
        assert_eq!((p.kind, p.format.as_str(), p.width, p.height), (MediaKind::Raw, "IIQ", 24, 16));
        let why = p.preview_only.expect("marked preview only");
        assert!(why.contains("600x400") && why.contains("24x16"), "{why}");
        let (img, src) = load_bytes(&b, 12).unwrap();
        assert_eq!((img.width, img.height, src.raw), (12, 8, false));
        assert!(embedded_preview_srgb(&b, 12).is_some());
        // the same pixels without the private block are a small ordinary image
        let plain = probe_bytes("small.tif", &tiff_shell(24, 16, false)).unwrap();
        assert_eq!((plain.kind, plain.preview_only, plain.width, plain.height), (MediaKind::Image, None, 24, 16));
        assert!(lcc_raw::probe(&tiff_shell(24, 16, false)).is_none());

        // TIFFs preserving camera Make tags (SONY, NIKON, etc.) are ordinary images, not raws (#281)
        for make in ["SONY", "NIKON CORPORATION", "PENTAX", "RICOH", "SAMSUNG"] {
            use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
            let mut ifd0 = IfdBuilder::new();
            ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![24]));
            ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![16]));
            ifd0.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
            ifd0.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
            ifd0.set(t::PHOTOMETRIC, Value::Short(vec![2]));
            ifd0.set(t::COMPRESSION, Value::Short(vec![1]));
            ifd0.set(t::MAKE, Value::Ascii(make.into()));
            let px: Vec<u8> = (0..24 * 16).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
            ifd0.set_image(ImageData::Strips { rows_per_strip: 16, strips: vec![px] });
            let bytes = TiffWriter::default().write(&[ifd0]).unwrap();
            let p = probe_bytes("photo.tif", &bytes).unwrap();
            assert_eq!((p.kind, p.preview_only, p.width, p.height), (MediaKind::Image, None, 24, 16), "make: {make}");
            let (img, src) = load_bytes(&bytes, 24).unwrap();
            assert_eq!((img.width, img.height, src.raw), (24, 16, false), "make: {make}");
        }
    }

    /// Recognised raw containers we don't decode (Sigma X3F here; the preview's first byte is
    /// overwritten in the file, as Minolta and Epson files do) import as preview only with the JPEG's size, instead of failing.
    #[test]
    fn undecodable_container_with_a_preview_imports_as_preview_only() {
        let px: Vec<u8> = (0..40 * 30).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
        let mut jpeg = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
        jpeg[0] = 0x02;
        let mut f = b"FOVb\x02\0\x02\0".to_vec();
        f.extend(std::iter::repeat_n(0x11u8, 300));
        f.extend_from_slice(&jpeg);
        f.extend(std::iter::repeat_n(0x22u8, 300));
        let p = probe_bytes("A.X3F", &f).unwrap();
        assert_eq!((p.kind, p.format.as_str(), p.width, p.height), (MediaKind::Raw, "X3F", 40, 30));
        assert!(p.preview_only.is_some_and(|w| w.contains("X3f")));
        let (img, src) = load_bytes(&f, 20).unwrap();
        assert_eq!((img.width, img.height, src.raw), (20, 15, false));
        // without a JPEG: a clear error
        let e = probe_bytes("A.X3F", b"FOVb\x02\0\x02\0 nothing here").unwrap_err();
        assert!(e.contains("without an embedded preview"), "{e}");
    }

    /// Issue #1275: an uncompressed Leaf MOS (IFD0 is the 16-bit mosaic, no Make tag; Leaf's data block `0x8606`
    /// holds the preview) imports as a raw shown from its preview, not as a greyscale image of the mosaic.
    #[test]
    fn uncompressed_leaf_mos_imports_as_a_preview_only_raw() {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
        let px: Vec<u8> = (0..40 * 30).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
        let jpeg = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
        let mos = |leaf_data: bool| {
            let mut ifd0 = IfdBuilder::new();
            ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![16]));
            ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![12]));
            ifd0.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
            ifd0.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
            ifd0.set(t::PHOTOMETRIC, Value::Short(vec![1]));
            ifd0.set(t::COMPRESSION, Value::Short(vec![1]));
            ifd0.set_image(ImageData::Tiles { tile_width: 16, tile_height: 12, tiles: vec![vec![0x30; 16 * 12 * 2]] });
            if leaf_data {
                ifd0.set(0x8606, Value::Undefined([&b"PKTS\0\0\0\x01"[..], &jpeg].concat()));
            }
            TiffWriter::default().write(&[ifd0]).unwrap()
        };
        let p = probe_bytes("aptus22.mos", &mos(true)).unwrap();
        assert_eq!((p.kind, p.format.as_str(), p.width, p.height), (MediaKind::Raw, "MOS", 40, 30));
        assert!(p.preview_only.is_some_and(|why| !why.is_empty()));
        let (img, src) = load_bytes(&mos(true), 20).unwrap();
        assert_eq!((img.width, img.height, src.raw), (20, 15, false));
        // the same grey image without Leaf's block is an ordinary 16-bit TIFF
        let plain = probe_bytes("grey.tif", &mos(false)).unwrap();
        assert_eq!((plain.kind, plain.preview_only, plain.width, plain.height), (MediaKind::Image, None, 16, 12));
    }

    /// A GoPro GPR (DNG with VC-5 coded data, no preview anywhere) imports, described from its headers, and
    /// develops from its sensor data.
    #[test]
    fn gopro_vc5_dng_imports_and_loads() {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
        let mut ifd = IfdBuilder::new();
        ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
        ifd.set(t::IMAGE_WIDTH, Value::Long(vec![64]));
        ifd.set(t::IMAGE_LENGTH, Value::Long(vec![48]));
        ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
        ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
        ifd.set(t::PHOTOMETRIC, Value::Short(vec![32803]));
        ifd.set(t::COMPRESSION, Value::Short(vec![9]));
        ifd.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
        ifd.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
        ifd.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
        ifd.set(t::WHITE_LEVEL, Value::Short(vec![16383]));
        let tile = lcc_raw::testdata::vc5_stream(64, 48, [4000, 8192, 8192, 8192], 0);
        ifd.set_image(ImageData::Tiles { tile_width: 64, tile_height: 48, tiles: vec![tile] });
        let f = TiffWriter::default().write(&[ifd]).unwrap();
        assert!(crate::import::EXTENSIONS.contains(&"gpr"), "folder imports find .GPR files");
        let p = probe_bytes("GOPR0001.GPR", &f).unwrap();
        assert_eq!((p.kind, p.preview_only, p.width, p.height), (MediaKind::Raw, None, 64, 48));
        let (img, src) = load_bytes(&f, 64).unwrap();
        assert_eq!((img.width, img.height, src.raw), (64, 48, true));
    }

    /// FITS (issue #1604): its three extensions are imported, the file is described from its header as a raw photo
    /// (the header cards fill the metadata) and it loads from its samples.
    #[test]
    fn fits_probes_and_loads_as_a_raw_photo() {
        for ext in ["fits", "fit", "fts"] {
            let name = format!("M 31.{ext}");
            assert!(crate::import::is_supported(std::path::Path::new(&name)), "folder imports find {name}");
        }
        let kw = |name: &str, value: i32| format!("{:<80}", format!("{name:<8}= {value:>20}"));
        let card = |text: &str| format!("{text:<80}");
        let cards = [
            card("SIMPLE  =                    T"),
            kw("BITPIX", 16),
            kw("NAXIS", 2),
            kw("NAXIS1", 16),
            kw("NAXIS2", 8),
            kw("BZERO", 32768),
            card("BAYERPAT= 'RGGB    '"),
            card("DATE-OBS= '2026-11-28T12:34:56'"),
            card("INSTRUME= 'ZWO ASI260MC'"),
            card("EXPTIME =              120.5"),
            card("OBJECT  = 'M 31    '"),
        ];
        // a header unit (whole 2880-byte blocks) and its samples
        let file = |cards: &[String], data: &[u8]| -> Vec<u8> {
            let mut out: Vec<u8> = cards.iter().flat_map(|c| c.as_bytes().iter().copied()).collect();
            out.extend_from_slice(b"END");
            out.resize(out.len().div_ceil(2880) * 2880, b' ');
            out.extend_from_slice(data);
            out
        };
        let f = file(&cards, &(0..16 * 8).flat_map(|i| ((i * 997 % 60000 + 500 - 32768) as i16).to_be_bytes()).collect::<Vec<u8>>());
        for name in ["M31.FITS", "m31.fit", "m31.fts"] {
            let p = probe_bytes(name, &f).unwrap();
            assert_eq!((p.kind, p.preview_only.as_ref(), p.width, p.height), (MediaKind::Raw, None, 16, 8), "{name}");
            assert_eq!(p.format, name.rsplit_once('.').map(|(_, e)| e.to_uppercase()).unwrap_or_default(), "its extension, as for any raw");
            assert_eq!((p.meta.camera_model.as_str(), p.meta.camera.as_str()), ("ZWO ASI260MC", "ZWO ASI260MC"));
            assert_eq!(p.meta.exposure_time, Some(120.5));
            assert!(p.captured.as_deref().is_some_and(|c| c.starts_with("2026-11-28T12:34:56")), "{:?}", p.captured);
            assert_eq!(p.orientation, Some(Orientation::Normal));
        }
        // a variant that cannot be read is refused, saying why (a FITS file has no embedded preview to show instead)
        let cube = file(
            &[
                card("SIMPLE  =                    T"),
                kw("BITPIX", 16),
                kw("NAXIS", 4),
                kw("NAXIS1", 2),
                kw("NAXIS2", 2),
                kw("NAXIS3", 2),
                kw("NAXIS4", 2),
            ],
            &[0; 16],
        );
        let err = probe_bytes("cube.fits", &cube).unwrap_err();
        assert!(err.contains("4 axes") && err.contains("without an embedded preview"), "{err}");
        let (img, src) = load_bytes(&f, 64).unwrap();
        assert_eq!((img.width, img.height, src.raw), (16, 8, true));
    }

    /// Any failure of a recognised raw (not only an unsupported variant) can fall back to its preview;
    /// CR3 keeps its own wording.
    #[test]
    fn decode_failures_of_recognised_raws_may_fall_back_to_the_preview() {
        use lcc_raw::RawError;
        let cr3 = b"\0\0\0\x18ftypcrx \0\0\0\x01";
        assert_eq!(preview_reason(b"x", RawError::Unsupported("x".into())), Ok("x".to_string()));
        assert!(preview_reason(b"x", RawError::Corrupt("bad strip".into())).is_ok_and(|w| w.contains("bad strip")));
        assert!(preview_reason(b"x", RawError::Limit("too big")).is_ok());
        assert!(preview_reason(b"x", RawError::Tiff(lcc_tiff::TiffError::MissingTag(256))).is_ok());
        assert!(preview_reason(b"x", RawError::NotRaw).is_err());
        assert!(preview_reason(cr3, RawError::Corrupt("bad".into())).is_ok_and(|w| w.starts_with("CR3 ")));
    }

    /// A raw, browsed in the Import tab or imported, shows only renders in the loupe and the grid: never its camera
    /// JPEG nor a draft made from it. Once rendered, the loupe shows the cached render (any size), the grid its cached
    /// thumbnail, and after an edit the latest render with a look close enough.
    #[test]
    fn quick_jobs_show_only_renders_then_cached_ones() {
        use crate::media::QuickSource;
        let camera = |q: &crate::media::QuickJob| q.embedded.is_some() || q.draft.is_some();
        for local in [true, false] {
            let dir = std::env::temp_dir().join(format!("lc-quick-{}-{local}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("a.cr3");
            std::fs::write(&path, cr3_with_preview(96, 64)).unwrap();
            let mut s = crate::Session::new().with_fs();
            let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
            let id = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
            s.catalog.apply(lcc_catalog::Op::SetLocal { id, local }).unwrap();
            // loupe: before any render, no camera JPEG
            let q = s.quick_view_job(id, 1600, true).unwrap();
            assert!(!camera(&q), "local {local}: the loupe's first picture is a render");
            assert!(!matches!(q.run().quick, Some(QuickSource::Embedded | QuickSource::Draft)), "local {local}");
            // …and once the loupe has rendered it, that render (any size)
            let full = s.loupe_job(id, 48, 32, true).unwrap().run();
            assert!(full.rendered.is_ok() && full.quick.is_none());
            let q = s.quick_view_job(id, 1600, true).unwrap().run();
            assert_eq!(q.quick, Some(QuickSource::Cached), "local {local}");
            assert_eq!(q.rendered.unwrap().image.width, 48);
            // grid: the thumbnail is rendered (no camera JPEG first), then served from the cache
            let job = s.thumb_job(id, 128).unwrap();
            assert!(s.quick_thumb_job(&job).is_none_or(|q| !camera(&q)), "local {local}: the grid's");
            assert!(job.clone().run().rendered.is_ok());
            let job = s.thumb_job(id, 128).unwrap();
            assert!(s.quick_thumb_job(&job).is_none_or(|q| !camera(&q)));
            // an edit: never a draft from the camera JPEG; the latest render with a close look stands in
            s.execute("library.select", &serde_json::json!({"ids": [id.0]})).unwrap();
            s.execute("develop.set", &serde_json::json!({"control": "light.exposure", "value": 0.3})).unwrap();
            let job = s.thumb_job(id, 128).unwrap();
            assert!(s.quick_thumb_job(&job).is_none_or(|q| !camera(&q)), "local {local}: an edit's grid stand-in");
            assert!(!s.quick_view_job(id, 1600, true).is_some_and(|q| camera(&q)), "local {local}: an edit's loupe stand-in");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Issue #1448: a raw's grid cell must never stay empty. No view shows the camera JPEG first, so the grid renders
    /// the raw's thumbnail itself, whether or not its embedded preview can be read.
    #[test]
    fn a_raw_thumbnail_is_rendered_whether_or_not_its_preview_reads() {
        let dir = std::env::temp_dir().join(format!("lc-quick-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.cr3");
        std::fs::write(&path, cr3_with_preview(96, 64)).unwrap();
        let mut s = crate::Session::new().with_fs();
        let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
        // (browsed, not imported)
        s.catalog.apply(lcc_catalog::Op::SetLocal { id, local: true }).unwrap();
        s.media.preview_loader = Some(std::sync::Arc::new(|_: &str, _| None));
        assert!(!s.embedded_thumb_is_final(s.catalog.photo(id).unwrap()), "the grid queues the render");
        let job = s.thumb_job(id, 128).unwrap();
        assert!(s.quick_thumb_job(&job).is_none(), "nothing stands in: the render is the first picture");
        let q = job.run();
        assert!(q.rendered.is_ok(), "{:?}", q.rendered.err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An imported raw's grid thumbnail is its render (never its camera JPEG): that render is what the photo keeps
    /// showing once its original is missing and an update has changed the thumbnails' keys; with the file back, the
    /// thumbnail is rendered from it again.
    #[test]
    fn a_missing_raw_keeps_its_thumbnail_through_an_update() {
        use crate::media::QuickSource;
        let dir = std::env::temp_dir().join(format!("lc-kept-raw-{}", std::process::id()));
        let (src, lib) = (dir.join("card"), dir.join("lib"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&src).unwrap();
        let path = src.join("a.cr3");
        std::fs::write(&path, cr3_with_preview(96, 64)).unwrap();
        let id = {
            let mut s = crate::Session::new().with_fs();
            s.open_library(&lib, false).unwrap();
            let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
            let id = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
            let job = s.thumb_job(id, 128).unwrap();
            assert!(s.quick_thumb_job(&job).is_none(), "an imported raw's first thumbnail is its render");
            assert!(job.run().rendered.is_ok());
            let t = std::time::Instant::now();
            while s.media.rendered.queued_bytes() > 0 && t.elapsed() < std::time::Duration::from_secs(30) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            id
        };
        // the card is out, and the next start comes after more updates than earlier versions' thumbnails are
        // looked for under: only the thumbnail the photo kept can show
        std::fs::rename(&src, dir.join("card-out")).unwrap();
        let mut s = crate::Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s.media.thumb_version += crate::media::KEPT_VERSIONS + 1;
        let job = s.thumb_job(id, 128).unwrap();
        let q = job.clone().run();
        assert_eq!((q.quick, q.placement), (Some(QuickSource::Kept), None), "the kept thumbnail, claiming no placement");
        let img = q.rendered.expect("the kept thumbnail").image;
        assert_eq!(img.width.max(img.height), 128, "the thumbnail it showed before");
        // the card is back with another picture in the file: its thumbnail is rendered from it again
        std::fs::rename(dir.join("card-out"), &src).unwrap();
        std::fs::write(&path, cr3_with_preview(80, 40)).unwrap();
        let q = job.run();
        assert_ne!(q.quick, Some(QuickSource::Kept), "read from the file, not the kept thumbnail");
        assert!(q.rendered.is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Sony ARW of `model`: a 64 × 48 uncompressed 14-bit CFA strip in a SubIFD (as `crates/raw/tests/it/vendor_robust.rs`
    /// lays it out) whose IFD carries the full-frame 16–35 mm distortion table (tag 0x7037).
    fn sony_arw(model: &str) -> Vec<u8> {
        use lcc_tiff::tags::{self as t, photometric};
        use lcc_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};
        // 3:2, the aspect Sony's lens opcodes are limited to
        let (w, h) = (72u32, 48u32);
        let mut raw = IfdBuilder::new();
        raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
        raw.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
        raw.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
        raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![14]));
        raw.set(t::COMPRESSION, Value::Short(vec![1]));
        raw.set(t::PHOTOMETRIC, Value::Short(vec![photometric::CFA]));
        raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
        raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
        raw.set(0x7037, Value::SShort(vec![16, 0, 2, 7, 16, 28, 43, 61, 83, 109, 139, 175, 217, 267, 325, 395, 479]));
        raw.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![2000u16.to_le_bytes().repeat((w * h) as usize)] });
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("SONY".into()));
        ifd0.set(t::MODEL, Value::Ascii(model.into()));
        ifd0.add_sub_ifd(raw);
        TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
    }

    /// Sony's embedded distortion correction is read (a verified body's tables) but starts off, as for every raw
    /// outside the built-in formats: the ARW imports with "Enable Profile Corrections" off and counts as unedited;
    /// another body's tables aren't read at all.
    #[test]
    fn arw_with_lens_data_imports_with_profile_corrections_off() {
        let dir = std::env::temp_dir().join(format!("lc-arw-lens-default-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = crate::Session::new().with_fs();
        for (model, on) in [("ILCE-7RM6", true), ("ILCE-7M4", false)] {
            let path = dir.join(format!("{model}.arw"));
            std::fs::write(&path, sony_arw(model)).unwrap();
            let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
            let p = s.catalog.photo(lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap())).unwrap();
            assert_eq!((p.format.as_str(), p.embedded_lens.is_some(), p.develop.optics.lens_profile), ("ARW", on, false), "{model}");
            assert!(!p.is_edited(), "{model}: as imported");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// RW2 and DNG keep their default: the correction is on when the file carries one (RW2 distortion, a DNG's
    /// opcodes), off when it doesn't.
    #[test]
    fn rw2_and_dng_defaults_unchanged() {
        use lcc_catalog::{Photo, PhotoId, Source};
        let s = crate::Session::new();
        let lens = lcc_develop::EmbeddedLens { warp: Some(Default::default()), ..Default::default() };
        for format in ["RW2", "DNG"] {
            for embedded in [None, Some(lens)] {
                let name = format!("x.{format}");
                let mut p = Photo::new(PhotoId(1), Source::File { path: format!("/{name}") }, &name, format, 64, 48, "");
                p.kind = MediaKind::Raw;
                p.embedded_lens = embedded.map(Box::new);
                crate::import::apply_import_defaults(&s, &mut p);
                assert_eq!(p.develop.optics.lens_profile, embedded.is_some(), "{format} {embedded:?}");
            }
        }
    }

    /// A Canon CR3 whose lens the database matches (or any raw outside the built-in formats with lens data) starts
    /// with "Enable Profile Corrections" off and unedited, so browsing and culling never warp it; its own XMP
    /// with `LensProfileEnable=1` turns the correction on, and with the switch absent leaves it off.
    #[test]
    fn database_matched_raw_starts_with_profile_corrections_off() {
        use lcc_catalog::{Photo, PhotoId, Source};
        let s = crate::Session::new();
        let lens = lcc_develop::EmbeddedLens { warp: Some(Default::default()), ..Default::default() };
        let xmp = |switch: &str| {
            format!(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
                <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
                   crs:ProcessVersion="15.4" crs:Exposure2012="+0.50" {switch}/></rdf:RDF></x:xmpmeta>"#
            )
        };
        for format in ["CR3", "CR2", "NEF", "ARW", "ORF", "PEF"] {
            let new = || {
                let name = format!("x.{format}");
                let mut p = Photo::new(PhotoId(1), Source::File { path: format!("/{name}") }, &name, format, 64, 48, "");
                p.kind = MediaKind::Raw;
                p.embedded_lens = Some(Box::new(lens));
                crate::import::apply_import_defaults(&s, &mut p);
                p
            };
            let p = new();
            assert!(!p.develop.optics.lens_profile, "{format}: a new photo starts with the correction off");
            assert!(!p.is_edited() && *p.develop == p.camera_defaults(), "{format}");
            for (switch, on) in [(r#"crs:LensProfileEnable="1""#, true), ("", false), (r#"crs:LensProfileEnable="0""#, false)] {
                let mut p = new();
                let sc = crate::sidecar::parse_sidecar(&xmp(switch), crate::crs::Target::RawAbsolute).unwrap();
                crate::sidecar::merge_into(&mut p, &sc, "now");
                assert_eq!(p.develop.optics.lens_profile, on, "{format} {switch:?}");
            }
        }
    }

    /// A photo catalogued when import still turned every raw's lens correction on (a database match too) and never
    /// edited since counts as unedited; one with a history keeps counting its settings as edits.
    #[test]
    fn a_photo_imported_with_the_old_default_is_still_unedited() {
        use lcc_catalog::{HistoryStep, Photo, PhotoId, Source};
        let mut p = Photo::new(PhotoId(1), Source::File { path: "/x.CR3".into() }, "x.CR3", "CR3", 64, 48, "");
        p.kind = MediaKind::Raw;
        p.embedded_lens = Some(Box::new(lcc_develop::EmbeddedLens { warp: Some(Default::default()), ..Default::default() }));
        let mut d = p.camera_defaults();
        assert!(!d.optics.lens_profile);
        d.optics.lens_profile = true;
        p.develop = std::sync::Arc::new(d.clone());
        assert!(!p.is_edited(), "as an older build imported it");
        p.history.push(HistoryStep { label: "Lens Corrections".into(), settings: std::sync::Arc::new(d), batch: None });
        assert!(p.is_edited(), "turned on by the user");
    }

    /// Stored settings stay as they are when the library opens again: an ARW catalogued before its lens data was read
    /// (none, correction off) keeps the correction off and counts as unedited, and one whose user switched the
    /// correction off keeps it off.
    #[test]
    fn existing_photo_settings_are_not_rewritten() {
        use lcc_catalog::{Op, PhotoId};
        let dir = std::env::temp_dir().join(format!("lc-arw-lens-existing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (lib, files) = (dir.join("lib"), dir.join("files"));
        std::fs::create_dir_all(&files).unwrap();
        let mut s = crate::Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let import = |s: &mut crate::Session, name: &str| {
            let path = files.join(name);
            // trailing bytes of its own: not a duplicate of the other file
            std::fs::write(&path, [sony_arw("ILCE-7RM6"), name.as_bytes().to_vec()].concat()).unwrap();
            let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
            PhotoId(r["imported"][0].as_u64().unwrap())
        };
        let old = import(&mut s, "old.arw");
        // as a release that didn't read the Sony tables catalogued it
        let mut d = (*s.catalog.photo(old).unwrap().develop).clone();
        d.optics.lens_profile = false;
        let ops = vec![
            Op::SetEmbeddedLens { id: old, lens: None },
            Op::SetDevelop { id: old, settings: std::sync::Arc::new(d), label: "x".into(), edited: None },
        ];
        s.commit("x", Op::Batch { ops }).unwrap();
        let off = import(&mut s, "off.arw");
        s.execute("develop.merge", &serde_json::json!({"settings": {"optics": {"lens_profile": false}}})).unwrap();
        let before: Vec<_> = [old, off].iter().map(|id| s.catalog.photo(*id).unwrap().clone()).collect();
        assert!(before.iter().all(|p| !p.develop.optics.lens_profile));
        s.persist().unwrap();
        drop(s);
        let mut s = crate::Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        for b in &before {
            let p = s.catalog.photo(b.id).unwrap();
            assert_eq!((&p.develop, &p.embedded_lens), (&b.develop, &b.embedded_lens), "{}", p.file_name);
        }
        assert!(!s.catalog.photo(old).unwrap().is_edited(), "still as imported");
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Upstream #3783: a DNG's `ProfileToneCurve` is the finish stage's camera curve, so process V8
    /// extends it past its last point (the sensor's white, scene 1.0) with the stop roll-off as well. A
    /// curve that reaches white there renders as under V7 up to it and white past it; one that ends
    /// below white (here 0.9) keeps what Exposure lifts past the sensor's white apart instead of
    /// reaching 8-bit 255 within a stop.
    #[test]
    fn v8_extends_a_dng_tone_curve_past_white_in_stops() {
        use lcc_color::transfer::linear_to_srgb;
        use lcc_develop::{DevelopSettings, Process};
        use lcc_pipeline::SourceInfo;
        let code = |curve: &[f64], process: Process, y: f32| {
            let tone = lcc_raw::profile::ToneCurve::from_tag(curve).and_then(|c| super::dng_tone_curve(&c));
            let info = SourceInfo { raw: true, camera_tone: Some(tone.expect("a valid curve")), ..SourceInfo::default() };
            let s = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
            let o = lcc_pipeline::finish::base_tone(&s, &info, 1.0).apply(y);
            (linear_to_srgb(o.clamp(0.0, 1.0)) * 255.0).round()
        };
        let to_white = [0.0, 0.0, 0.03, 0.09, 0.18, 0.4, 0.5, 0.78, 1.0, 1.0];
        for y in [0.01, 0.05, 0.18, 0.5, 0.9] {
            assert_eq!(code(&to_white, Process::V8, y), code(&to_white, Process::V7, y), "{y}");
        }
        for y in [1.0, 2.0, 4.0] {
            assert_eq!((code(&to_white, Process::V7, y), code(&to_white, Process::V8, y)), (255.0, 255.0), "{y}");
        }
        let below_white = [0.0, 0.0, 0.03, 0.09, 0.18, 0.4, 0.5, 0.72, 1.0, 0.9];
        let at = |process, ev: f32| code(&below_white, process, ev.exp2());
        assert_eq!(at(Process::V8, 0.0), at(Process::V7, 0.0));
        assert_eq!(at(Process::V7, 1.0), 255.0, "V7 is frozen");
        let (white, beyond) = (at(Process::V8, 0.0), at(Process::V8, 1.0));
        assert!(beyond < 254.0 && beyond - white >= 3.0, "{white} then {beyond} a stop past the sensor's white");
    }

    /// An ILCE-7CR frame at ISO 50 (the sensor at ISO 100 with a stop more light) develops at half the level of the
    /// same sensor data at ISO 100: the decoder's baseline exposure reaches the render.
    #[test]
    fn a7cr_iso_50_develops_a_stop_darker_than_iso_100() {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};
        let arw = |iso: u16| {
            let (w, h) = (64u32, 48u32);
            let mut raw = IfdBuilder::new();
            raw.set(t::MAKE, Value::Ascii("SONY".into()));
            raw.set(t::MODEL, Value::Ascii("ILCE-7CR".into()));
            raw.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
            raw.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
            raw.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
            raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
            raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
            raw.set(t::COMPRESSION, Value::Short(vec![1]));
            raw.set(t::WHITE_LEVEL, Value::Long(vec![16383]));
            // a mid grey, far from clipping at either exposure
            let samples: Vec<u8> = (0..w * h).flat_map(|_| 3000u16.to_le_bytes()).collect();
            raw.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![samples] });
            let mut exif = IfdBuilder::new();
            exif.set(t::ISO_SPEED, Value::Short(vec![iso]));
            raw.set_child(t::EXIF_IFD, exif);
            TiffWriter::default().write(&[raw]).expect("the fixture writes")
        };
        let mean = |iso| {
            let (img, _) = load_bytes(&arw(iso), 64).expect("the fixture develops");
            let sum: f64 = img.data.iter().map(|p| p.iter().map(|v| f64::from(*v)).sum::<f64>()).sum();
            sum / (img.data.len() * 3) as f64
        };
        let (at_50, at_100) = (mean(50), mean(100));
        assert!(at_100 > 0.01, "the fixture develops to a visible level: {at_100}");
        let ratio = at_50 / at_100;
        assert!((ratio - 0.5).abs() < 0.01, "ISO 50 / ISO 100 = {ratio}");
    }

    // ---- bounded reads, gate weights and memo hygiene of the loaders (MF-READCAPS) ----

    thread_local! {
        /// What [`preview_window`] allocated on this thread, by kind ("prefix": a [`read_prefix_at`] read, "plan buffer":
        /// the planner's buffer of the file's length) and length, in order: the test seam of its bounded reads.
        pub(super) static ASKED: std::cell::RefCell<Vec<(&'static str, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// What `f` allocated, as [`ASKED`] says.
    fn asked_during<T>(f: impl FnOnce() -> T) -> (T, Vec<(&'static str, u64)>) {
        ASKED.with(|r| r.borrow_mut().clear());
        let out = f();
        (out, ASKED.with(|r| r.take()))
    }

    /// What `f` made [`read_prefix_at`] read, by length, in order.
    fn prefix_reads_during<T>(f: impl FnOnce() -> T) -> (T, Vec<u64>) {
        let (out, asked) = asked_during(f);
        (out, asked.into_iter().filter(|(kind, _)| *kind == "prefix").map(|(_, len)| len).collect())
    }

    /// Run `f` on another thread and fail if it does not finish: a FIFO opened the plain way waits for a writer for ever.
    fn within_5s<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_else(|_| panic!("{what} must not hang"))
    }

    #[cfg(unix)]
    fn fifo_named(dir: &lcc_testkit::TempDir, name: &str) -> String {
        let fifo = dir.path().join(name);
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        fifo.to_string_lossy().into_owned()
    }

    /// A FIFO, a directory and a missing file named like a raw are refused (not opened, not waited for, not read) by the
    /// file-reading entry points of the loaders: the film inputs and the quick preview.
    #[cfg(unix)]
    #[test]
    fn the_loaders_read_plain_files_only() {
        let dir = lcc_testkit::TempDir::new("lc-files-plain-only");
        let (nef, raf) = (fifo_named(&dir, "x.NEF"), fifo_named(&dir, "x.RAF"));
        let (n, o) = (nef.clone(), LoadOptions::default());
        assert_eq!(within_5s("the film inputs of a FIFO", move || film_inputs_of(&n, o)), None);
        let r = within_5s("the preview of a FIFO", move || preview_window(&raf, 512));
        assert!(r.is_err(), "{r:?}");
        let fs_preview = fs_preview_loader();
        assert!(within_5s("the preview loader on a FIFO", move || fs_preview(&nef, 512)).is_none());
        let subdir = dir.path().join("d.RAF");
        std::fs::create_dir(&subdir).unwrap();
        let sub = subdir.to_string_lossy().into_owned();
        assert_eq!(film_inputs_of(&sub, LoadOptions::default()), None);
        assert!(preview_window(&sub, 512).is_err());
        assert!(preview_window(&dir.path().join("missing.RAF").to_string_lossy(), 512).is_err());
    }

    /// A RAF whose header declares a preview ending at `extent`, in a sparse file of `total` bytes.
    fn raf_declaring(dir: &lcc_testkit::TempDir, name: &str, total: u64, extent: u64) -> String {
        use std::io::Write;
        let mut head = vec![0u8; 160];
        head[..16].copy_from_slice(b"FUJIFILMCCD-RAW ");
        head[84..88].copy_from_slice(&160u32.to_be_bytes());
        head[88..92].copy_from_slice(&u32::try_from(extent - 160).unwrap().to_be_bytes());
        let path = dir.path().join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(&head).unwrap();
        f.set_len(total).unwrap();
        path.to_string_lossy().into_owned()
    }

    /// A RAF header declaring a preview far past anything real costs no allocation: `preview_window` asks for the header's
    /// prefix and nothing more (the whole-file fallback's cue is `Ok(None)`), where a preview within the cap is read to
    /// its declared end, clamped to the file; and what a preview may declare stops at the cap, with the boundary on the
    /// cap's side.
    #[test]
    fn a_lying_raf_extent_is_not_allocated() {
        let dir = lcc_testkit::TempDir::new("lc-files-raf-extent");
        let header = lcc_raw::PREVIEW_PREFIX as u64;
        let (total, lie) = (100u64 << 20, 80u64 << 20);
        // the answer alone cannot tell: the unbounded read of 80 MiB of zeros also ends in `Ok(None)`. What was asked for can.
        let (read, reads) = prefix_reads_during(|| preview_window(&raf_declaring(&dir, "lie.raf", total, lie), 512));
        assert!(matches!(read, Ok(None)), "{read:?}");
        assert_eq!(reads, [header], "only the header's prefix is read for an extent past the cap, not the {lie} it declares");
        // one byte past the cap, in a file that holds it
        let (_, reads) = prefix_reads_during(|| preview_window(&raf_declaring(&dir, "past.raf", total, MAX_RAF_PREVIEW_EXTENT + 1), 512));
        assert_eq!(reads, [header], "an extent one byte past the cap is not read");
        // within the cap the prefix is grown to the declared end (the header route is live: the same wiring reads what it may) ...
        let (_, reads) = prefix_reads_during(|| preview_window(&raf_declaring(&dir, "ok.raf", 2 << 20, 1 << 20), 512));
        assert_eq!(reads.get(..2), Some(&[header, 1 << 20][..]), "the declared extent is read: {reads:?}");
        // ... and clamped to the file when the preview is padded past its end
        let (_, reads) = prefix_reads_during(|| preview_window(&raf_declaring(&dir, "padded.raf", 1 << 20, 3 << 20), 512));
        assert_eq!(reads.get(..2), Some(&[header, 1 << 20][..]), "an extent past a small file is clamped to the file: {reads:?}");
        // the cap: at it the extent is read, one past it is not; the file's own size still clamps a preview padded past its end
        assert_eq!(raf_prefix_len(MAX_RAF_PREVIEW_EXTENT, total), Some(MAX_RAF_PREVIEW_EXTENT));
        assert_eq!(raf_prefix_len(MAX_RAF_PREVIEW_EXTENT + 1, total), None);
        assert_eq!(raf_prefix_len(MAX_RAF_PREVIEW_EXTENT + 1, 1000), Some(1000));
        assert_eq!(raf_prefix_len(MAX_RAF_PREVIEW_EXTENT + 1, MAX_RAF_PREVIEW_EXTENT), Some(MAX_RAF_PREVIEW_EXTENT), "a file of exactly the cap");
        assert_eq!(raf_prefix_len(u64::MAX, u64::MAX), None);
        assert_eq!(raf_prefix_len(0, 0), Some(0));
    }

    /// A prefix longer than the file is refused rather than allocated.
    #[test]
    fn a_prefix_is_never_longer_than_the_file() {
        let dir = lcc_testkit::TempDir::new("lc-files-prefix");
        let path = dir.path().join("a.bin");
        std::fs::write(&path, [1u8; 10]).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let p = path.to_string_lossy();
        assert_eq!(read_prefix_at(&mut file, &p, 10, 10).unwrap(), vec![1u8; 10]);
        assert_eq!(read_prefix_at(&mut file, &p, 0, 10).unwrap(), Vec::<u8>::new());
        assert!(read_prefix_at(&mut file, &p, 11, 10).is_err());
        assert!(read_prefix_at(&mut file, &p, u64::MAX, 10).is_err());
    }

    /// The plain loader and the pair loader share one read-weigh-decode protocol ([`fs_load_on`]), differing in the
    /// weight rule and the decode they bring: the rule sees the bytes just read and the edge asked for, and the decode
    /// then gets those same bytes. A file that cannot be read is neither weighed nor decoded (nothing to count), and the
    /// decode's error comes back as it is.
    #[test]
    fn the_loaders_read_then_weigh_then_decode_the_same_bytes() {
        let dir = lcc_testkit::TempDir::new("lc-files-one-protocol");
        let path = dir.path().join("a.bin");
        std::fs::write(&path, [9u8; 1000]).unwrap();
        let p = path.to_string_lossy().into_owned();
        let steps = std::cell::RefCell::new(Vec::<String>::new());
        let weigh = |bytes: &[u8], edge: usize| {
            steps.borrow_mut().push(format!("weigh {} bytes at {edge}", bytes.len()));
            7
        };
        let decode = |bytes: Vec<u8>| {
            steps.borrow_mut().push(format!("decode {} bytes, first {}", bytes.len(), bytes[0]));
            Ok::<_, String>(bytes.len())
        };
        assert_eq!(fs_load_on(crate::memory::work_gate(), &p, 200, weigh, decode), Ok(1000));
        assert_eq!(*steps.borrow(), ["weigh 1000 bytes at 200", "decode 1000 bytes, first 9"]);
        // the plain loader's decode gets the same bytes through the same path
        assert_eq!(fs_load(&p, 200, |bytes| Ok::<_, String>(bytes.len())), Ok(1000));
        // no such file: an error naming it, neither weighed nor decoded
        steps.borrow_mut().clear();
        let missing = dir.path().join("missing.bin").to_string_lossy().into_owned();
        let e = fs_load_on(crate::memory::work_gate(), &missing, 200, weigh, decode).unwrap_err();
        assert!(e.contains("missing.bin"), "{e}");
        assert!(steps.borrow().is_empty(), "{:?}", steps.borrow());
        // the decode's error is the result
        let failed = fs_load_on(crate::memory::work_gate(), &p, 200, weigh, |_| Err::<usize, _>("does not decode".to_string()));
        assert_eq!(failed, Err("does not decode".to_string()));
    }

    /// The memory gate counts a pair load as two pictures: never less than the file times 4 (a thumbnail) or 10, and
    /// never less than a plain load of the same pixels; the thumbnail edge itself is a thumbnail.
    #[test]
    fn a_pair_load_weighs_the_pixels_and_the_file() {
        let (w, h) = (1600u32, 1200u32);
        let flat = vec![90u8; (w * h * 3) as usize];
        let png = lcc_codecs::encode_png(&EncodeImage::new(w, h, 3, Samples::U8(&flat)), &EncodeMeta::default()).unwrap();
        assert!(png.len() * 10 < (w * h) as usize, "the fixture is small for its pixels");
        assert!(pair_weight(&png, usize::MAX) >= (w * h) as usize * 15, "pixels, not file size");
        // a file the header can't describe counts its size times the pair factor, and the factor changes just past the thumbnail edge
        let junk = vec![7u8; 1000];
        let edge = crate::media::SourceLevel::Thumb.max_edge();
        assert_eq!(pair_weight(&junk, edge), 4000);
        assert_eq!(pair_weight(&junk, edge + 1), 10_000);
        assert_eq!(pair_weight(&junk, 0), 4000);
        assert_eq!(pair_weight(&[], usize::MAX), 0);
        assert!(pair_weight(&junk, usize::MAX) >= load_weight(&junk, usize::MAX));
    }

    /// What a loader counts for a file before it reads it: its length, and nothing for a file that cannot be statted (the
    /// read that follows fails before it holds a byte). (A length past `usize` counts as `usize::MAX`: a 32-bit rule the
    /// 64-bit hosts cannot make a file for.)
    #[test]
    fn a_file_counts_at_the_gate_as_its_length_and_one_that_cannot_be_statted_as_nothing() {
        let dir = lcc_testkit::TempDir::new("lc-files-gate-len");
        let path = dir.path().join("a.bin");
        std::fs::write(&path, vec![5u8; 1234]).unwrap();
        assert_eq!(gate_len(&path.to_string_lossy()), 1234);
        std::fs::write(&path, []).unwrap();
        assert_eq!(gate_len(&path.to_string_lossy()), 0, "an empty file counts nothing, as one that is not there");
        assert_eq!(gate_len(&dir.path().join("missing.bin").to_string_lossy()), 0);
        assert_eq!(gate_len(""), 0);
    }

    /// Interactive work is counted at the gate and never waits for room (it is the photo the user is looking at); background
    /// work (grid thumbnails, prefetch) waits its turn, and is let in when the room is there.
    #[test]
    fn interactive_work_is_counted_at_the_gate_and_background_work_waits_for_room() {
        use crate::memory::WorkGate;
        let gate = Arc::new(WorkGate::new(100));
        let held = gate.acquire(80);
        // not background: the gate is over its limit with this request, and it is counted all the same
        let g = gate.clone();
        let counted = within_5s("an interactive acquire", move || {
            let _permit = gate_acquire(&g, 500);
            (g.usage().0, g.waits().0)
        });
        assert_eq!(counted, (580, 0), "counted beside what is held, and it did not wait");
        assert_eq!(gate.usage().0, 80, "and given back");
        // background: waits until what is held is gone
        let (g, (tx, rx)) = (gate.clone(), std::sync::mpsc::channel());
        let worker = std::thread::spawn(move || {
            crate::memory::in_background(|| {
                let _permit = gate_acquire(&g, 50);
                tx.send(g.usage().0).unwrap();
            });
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(rx.try_recv().is_err(), "a background acquire that does not fit waits");
        assert_eq!(gate.usage().0, 80, "and holds nothing while it does");
        drop(held);
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(30)), Ok(50), "it goes in once the room is there");
        worker.join().unwrap();
        assert_eq!(gate.usage().0, 0);
    }

    /// A load holds one permit at a time: the file's length while it is read, then (the first one given back, so the second
    /// can never wait on it) the weight of the decode, whichever rule weighs. Nothing is held once it is over, whether the
    /// decode succeeded, failed, or the file could not be read.
    #[test]
    fn a_load_reads_under_the_file_length_and_decodes_under_the_weight_one_permit_at_a_time() {
        use crate::memory::WorkGate;
        let dir = lcc_testkit::TempDir::new("lc-files-permits");
        let path = dir.path().join("a.bin");
        std::fs::write(&path, vec![9u8; 1000]).unwrap();
        let p = path.to_string_lossy().into_owned();
        let gate = WorkGate::new(1 << 30);
        for (what, rule) in [("the plain rule", load_weight as fn(&[u8], usize) -> usize), ("the pair rule", pair_weight)] {
            let held = std::cell::RefCell::new(Vec::<(&str, usize)>::new());
            let at = |step: &'static str| held.borrow_mut().push((step, gate.usage().0));
            let weight = |bytes: &[u8], edge: usize| {
                at("weighing");
                rule(bytes, edge)
            };
            let r = fs_load_on(&gate, &p, 1000, weight, |bytes| {
                at("decoding");
                Ok::<_, String>(bytes.len())
            });
            assert_eq!(r, Ok(1000), "{what}");
            let weighed = rule(&[9u8; 1000], 1000);
            assert!(weighed > 1000, "{what}: the fixture is one the rule counts for more than its length ({weighed})");
            assert_eq!(*held.borrow(), [("weighing", 1000), ("decoding", weighed)], "{what}: read under the length, decoded under the weight alone");
            assert_eq!(gate.usage().0, 0, "{what}: nothing is held after");
            // a decode that fails, and a file that is not there, leave nothing held either
            assert!(fs_load_on(&gate, &p, 1000, rule, |_| Err::<(), _>("no".to_string())).is_err());
            assert_eq!(gate.usage().0, 0, "{what}: after a failed decode");
            assert!(fs_load_on(&gate, &dir.path().join("missing").to_string_lossy(), 1000, rule, |_| Ok::<_, String>(())).is_err());
            assert_eq!(gate.usage().0, 0, "{what}: after a file that could not be read");
        }
        // the plain loader counts the weight of the plain rule at the process gate: whatever else holds it, this decode is counted
        // for at least that much (a loader weighing less would be seen)
        let big = dir.path().join("big.bin");
        std::fs::write(&big, vec![9u8; 1 << 20]).unwrap();
        let bp = big.to_string_lossy().into_owned();
        let weight = load_weight(&vec![9u8; 1 << 20], 1000);
        let held = fs_load(&bp, 1000, |_| Ok::<_, String>(crate::memory::work_gate().usage().0)).unwrap();
        assert!(held >= weight, "the plain loader's decode counts for {weight} at the gate, not {held}");
    }

    /// The two loaders ask the gate for their own weights (R34): the plain one for [`load_weight`] and the pair loader for
    /// [`pair_weight`] (more: it holds two pictures), each exactly, alone (the read's permit given back before the decode's
    /// is taken), and each gives it all back. The file is one the two rules count differently, so a loader that weighed with
    /// the other's rule is seen. The pair loader's gate and decode are this test's own ([`pair_loader_on`], which
    /// [`fs_pair_loader`] is made of at the process's gate); the decode reports what the gate holds while it runs.
    #[test]
    fn each_loader_asks_the_gate_for_its_own_weight_and_gives_it_back() {
        use crate::memory::WorkGate;
        let dir = lcc_testkit::TempDir::new("lc-files-loader-weights");
        let path = dir.path().join("a.bin");
        let bytes = vec![9u8; 1000];
        std::fs::write(&path, &bytes).unwrap();
        let p = path.to_string_lossy().into_owned();
        let edge = 1000;
        let (plain, pair) = (load_weight(&bytes, edge), pair_weight(&bytes, edge));
        assert!(plain > bytes.len() && pair > plain, "the fixture is one the rules count differently: {plain} and {pair}");

        // the plain loader, at a gate of the test's own
        let gate = WorkGate::new(1 << 30);
        let held = fs_load_at(&gate, &p, edge, |_| Ok::<_, String>(gate.usage().0)).unwrap();
        assert_eq!(held, plain, "the plain loader's decode is counted for its own weight, alone");
        assert_eq!(gate.usage().0, 0, "and given back");

        // the pair loader, through the one `fs_pair_loader` is made of
        static GATE: std::sync::OnceLock<WorkGate> = std::sync::OnceLock::new();
        let gate = GATE.get_or_init(|| WorkGate::new(1 << 30));
        let seen = Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));
        let record = seen.clone();
        let loader = pair_loader_on(gate, move |_, _, _, _| {
            record.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(gate.usage().0);
            Err("stops here".to_string())
        });
        let r = loader(&p, edge, &DenoiseSpec::default(), LoadOptions::default());
        assert_eq!(r.err().as_deref(), Some("stops here"), "the decode is the one the loader was given");
        assert_eq!(
            *seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            [pair],
            "the pair loader's decode is counted for its own weight, alone"
        );
        assert_eq!(gate.usage().0, 0, "and given back, a failed decode too");
    }

    /// The loaders the session installs are the ones that wait at the process's memory gate and decode for real (R-A46): the
    /// test above drives the seam (`pair_loader_on`, `fs_load_at`) with a gate and a decode of its own, which a change to
    /// the one line each loader is made of (another gate, a stub decode) would leave passing. Here the real loaders are
    /// asked, for a real picture, as background work, while the whole of the process's gate is held: each waits (it does
    /// not finish while the memory is held) and, the memory given back, decodes the picture (8 by 8). A loader that took
    /// its permit at another gate finishes at once and fails the first half; a stub decode fails the second.
    #[test]
    fn the_loaders_the_session_installs_wait_at_the_process_gate_and_decode_for_real() {
        type Load = Box<dyn FnOnce() -> Result<(usize, usize), String> + Send>;
        let dir = lcc_testkit::TempDir::new("lc-files-loader-wiring");
        let png = lcc_codecs::encode_png(&EncodeImage::new(8, 8, 3, Samples::U8(&[90u8; 8 * 8 * 3])), &EncodeMeta::default()).unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, &png).unwrap();
        let p = path.to_string_lossy().into_owned();
        let (plain, _probe) = fs_hooks();
        let pair = fs_pair_loader();
        let (for_plain, for_pair) = (p.clone(), p);
        let loads: [(&str, Load); 2] = [
            ("the plain loader", Box::new(move || plain(&for_plain, 64, LoadOptions::default()).map(|(img, _)| (img.width, img.height)))),
            (
                "the pair loader",
                Box::new(move || pair(&for_pair, 64, &DenoiseSpec::default(), LoadOptions::default()).map(|(img, ..)| (img.width, img.height))),
            ),
        ];
        for (what, load) in loads {
            let gate = crate::memory::work_gate();
            let held = gate.acquire_urgent(gate.usage().1);
            let (tx, rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let _ = tx.send(crate::memory::in_background(load));
            });
            let early = rx.recv_timeout(std::time::Duration::from_millis(300));
            drop(held);
            assert!(early.is_err(), "{what} finished while the whole process gate was held: {early:?}");
            let late = rx.recv_timeout(std::time::Duration::from_secs(60));
            assert_eq!(late, Ok(Ok((8, 8))), "{what}: with the memory given back it decodes the picture");
            assert!(worker.join().is_ok());
        }
    }

    /// The film-input memo is keyed by what changes the colour model (the decoders and the installed profiles, not only
    /// the camera choice) and by the file's modification time to the nanosecond, and is emptied at its cap.
    #[test]
    fn the_film_input_memo_is_keyed_by_the_decode_and_bounded() {
        let base = LoadOptions::default();
        let stamp = (10u64, Some(1_000_000_001u128));
        let key = |o: &LoadOptions, profiles: u64, stamp| known_film_key("/a/b.dng", stamp, o, profiles);
        let k = key(&base, 1, stamp);
        assert_eq!(k, key(&base.clone(), 1, stamp), "the same decode is the same key");
        assert_ne!(k, key(&LoadOptions { decoders: base.decoders ^ 1, ..base.clone() }, 1, stamp), "decoders");
        assert_ne!(k, key(&base, 2, stamp), "installed profiles");
        assert_ne!(k, key(&LoadOptions { camera: "dcp:x".into(), ..base.clone() }, 1, stamp), "camera");
        assert_ne!(k, key(&base, 1, (10, Some(1_000_000_002))), "a rewrite within the same second");
        assert_ne!(k, key(&base, 1, (11, Some(1_000_000_001))), "size");

        let mut memo = std::collections::HashMap::new();
        for i in 0..7 {
            remember_capped(&mut memo, 3, format!("k{i}"), i);
            assert!(memo.len() <= 3, "{} entries after {i}", memo.len());
        }
        // the newest is kept, and re-remembering a held key does not empty the memo
        assert_eq!(memo.get("k6"), Some(&6));
        let before = memo.len();
        remember_capped(&mut memo, 3, "k6".into(), 60);
        assert_eq!((memo.len(), memo.get("k6")), (before, Some(&60)));
    }

    /// A lookup that counts how often it is made, and says `what`.
    fn counted(looks: &std::cell::Cell<u32>, what: FilmLookup) -> impl FnOnce() -> FilmLookup + '_ {
        move || {
            looks.set(looks.get() + 1);
            what
        }
    }

    /// The raw whose inputs the memo tests ask about.
    fn a_raw() -> FilmLookup {
        FilmLookup::Answer((Some(1.5), Some([0.1, 0.2, 0.3])))
    }

    fn corrupt() -> FilmLookup {
        FilmLookup::Undecodable("truncated".into())
    }

    /// The film-input memo remembers an answer, including that the file is not a raw, until the file changes (the key
    /// does); a file that does not decode is remembered too, but only for an interval (see the next tests); a file that
    /// could not be read is never remembered (an I/O error or an unplugged drive says nothing about the file): that is
    /// asked again. It stays within its cap whichever it holds. Time is the test's own (`now`), a memo its own.
    #[test]
    fn the_film_input_memo_remembers_answers_and_not_unread_files() {
        let memo = FilmMemo::default();
        let looks = std::cell::Cell::new(0u32);
        let now = std::time::Instant::now();
        // (`late`: any time after the interval: an answer does not age)
        let late = now + 1000 * UNDECODABLE_RETRY;
        let ask = |key: &str, at: std::time::Instant, what: FilmLookup| {
            film_inputs_remembered(&memo, 8, key.to_string(), true, || at, || true, counted(&looks, what))
        };
        // an answer, asked again with a lookup that would say something else, and long after
        assert_eq!(ask("raw", now, a_raw()), a_raw());
        assert_eq!(ask("raw", now, FilmLookup::Unread), a_raw(), "remembered");
        assert_eq!(ask("raw", late, FilmLookup::Unread), a_raw(), "an answer does not age");
        assert_eq!(looks.get(), 1);
        // a file that is not a raw is an answer too, and is not the same as one that does not decode
        assert_eq!(ask("jpeg", now, FilmLookup::NotRaw), FilmLookup::NotRaw);
        assert_eq!(ask("jpeg", late, a_raw()), FilmLookup::NotRaw, "remembered for good");
        assert_eq!(looks.get(), 2);
        // a file that could not be read is looked at every time, and gives its answer once it can be read
        assert_eq!(ask("offline", now, FilmLookup::Unread), FilmLookup::Unread);
        assert_eq!(ask("offline", now, FilmLookup::Unread), FilmLookup::Unread);
        assert_eq!(looks.get(), 4, "an unread file is asked again");
        assert!(!memo.holds("offline"));
        assert_eq!(ask("offline", now, a_raw()), a_raw());
        assert_eq!(ask("offline", now, FilmLookup::Unread), a_raw(), "now remembered");
        assert_eq!(looks.get(), 5);
        // the cap holds for failures too
        for i in 0..10 {
            ask(&format!("bad{i}"), now, corrupt());
            assert!(memo.len() <= 8, "{} entries after {i}", memo.len());
        }
    }

    /// A file that does not decode is remembered for [`UNDECODABLE_RETRY`] and no longer: inside the interval it is not
    /// read again (a corrupt file is not decoded at every slider tick), at the interval and after it it is decoded again,
    /// and what that finds replaces the failure (R04: a failure the machine caused, such as the allocator refusing, does
    /// not stay the photo's for the life of the process). Pinned at, below and above the interval.
    #[test]
    fn a_file_that_does_not_decode_is_asked_again_after_the_interval_and_not_within_it() {
        let memo = FilmMemo::default();
        let looks = std::cell::Cell::new(0u32);
        let t0 = std::time::Instant::now();
        let ask =
            |at: std::time::Instant, what: FilmLookup| film_inputs_remembered(&memo, 8, "k".into(), true, || at, || true, counted(&looks, what));
        let refused = || FilmLookup::Undecodable("not enough memory to develop this raw".into());
        assert_eq!(ask(t0, refused()), refused());
        assert_eq!(looks.get(), 1);
        // inside the interval, to the last nanosecond: remembered, with the reason, and the lookup is not run
        let just_inside = t0 + UNDECODABLE_RETRY - std::time::Duration::from_nanos(1);
        for at in [t0, t0 + UNDECODABLE_RETRY / 2, just_inside] {
            assert_eq!(ask(at, a_raw()), refused(), "within the interval the failure stands");
        }
        assert_eq!(looks.get(), 1, "the file was not decoded again within the interval");
        // at the interval: asked again, and the machine can do it now
        assert_eq!(ask(t0 + UNDECODABLE_RETRY, a_raw()), a_raw());
        assert_eq!(looks.get(), 2, "at the interval the file is decoded again");
        // and that answer is kept for good, as any answer is
        assert_eq!(ask(t0 + 100 * UNDECODABLE_RETRY, FilmLookup::Unread), a_raw());
        assert_eq!(looks.get(), 2);
    }

    /// A transient failure and a deterministic one differ by what the next ask finds, and the interval is what lets that
    /// show (R46): the first is a failure once and an answer after; the second fails every time it is asked, once an
    /// interval, and is not asked in between.
    #[test]
    fn a_transient_failure_clears_and_a_deterministic_one_is_retried_once_an_interval() {
        let (transient, lasting) = (FilmMemo::default(), FilmMemo::default());
        let looks = std::cell::Cell::new(0u32);
        let t0 = std::time::Instant::now();
        let ask = |memo: &FilmMemo, at: std::time::Instant, what: FilmLookup| {
            film_inputs_remembered(memo, 8, "k".into(), true, || at, || true, counted(&looks, what))
        };
        let oom = || FilmLookup::Undecodable("not enough memory".into());
        // the transient one: refused, then (after the interval) develops
        assert_eq!(ask(&transient, t0, oom()), oom());
        assert_eq!(ask(&transient, t0 + UNDECODABLE_RETRY, a_raw()), a_raw(), "the refusal was the machine's: the photo has its inputs");
        // the deterministic one: refused at every ask the interval allows, and only those
        let mut asked = 0;
        for tick in 0..10u32 {
            let at = t0 + UNDECODABLE_RETRY * tick / 2;
            let before = looks.get();
            assert_eq!(ask(&lasting, at, corrupt()), corrupt());
            asked += looks.get() - before;
        }
        // ten asks, at every half interval, make five decodes (t = 0, 1, 2, 3, 4 intervals)
        assert_eq!(asked, 5, "a corrupt file is decoded once an interval, not at every ask");
        assert_eq!(lasting.failures(), 5, "and each is a failure remembered");
        assert_eq!(transient.failures(), 1);
    }

    /// A file replaced between the stat that made the key and the read is answered, but not remembered under the stamp it
    /// had before (the answer is for other contents than the key names); one still as it was is remembered.
    #[test]
    fn a_file_that_changed_while_it_was_read_is_not_remembered_under_its_old_stamp() {
        let memo = FilmMemo::default();
        let now = std::time::Instant::now();
        for (what, answer) in [("raw", a_raw()), ("not a raw", FilmLookup::NotRaw), ("corrupt", corrupt())] {
            let key = format!("replaced {what}");
            assert_eq!(film_inputs_remembered(&memo, 8, key.clone(), true, || now, || false, || answer.clone()), answer, "{what}: still answered");
            assert!(!memo.holds(&key), "{what}: not remembered under the old stamp");
            let key = format!("untouched {what}");
            assert_eq!(film_inputs_remembered(&memo, 8, key.clone(), true, || now, || true, || answer.clone()), answer);
            assert!(memo.holds(&key), "{what}: remembered when the file is as it was");
        }
        assert_eq!(memo.failures(), 1, "only the failure that was remembered is counted");
    }

    /// Each failure remembered is counted once (and logged with it), and nothing else is: not a hit on the entry, not an
    /// answer, not a file that could not be read.
    #[test]
    fn each_remembered_failure_is_counted_once() {
        let memo = FilmMemo::default();
        let t0 = std::time::Instant::now();
        let ask = |key: &str, at: std::time::Instant, what: FilmLookup| film_inputs_remembered(&memo, 8, key.into(), true, || at, || true, || what);
        assert_eq!(memo.failures(), 0);
        ask("a", t0, a_raw());
        ask("b", t0, FilmLookup::NotRaw);
        ask("c", t0, FilmLookup::Unread);
        assert_eq!(memo.failures(), 0, "answers and unread files are not failures");
        ask("d", t0, corrupt());
        assert_eq!(memo.failures(), 1);
        ask("d", t0 + UNDECODABLE_RETRY / 2, a_raw());
        assert_eq!(memo.failures(), 1, "asking again inside the interval is a hit, not a new failure");
        ask("e", t0, corrupt());
        assert_eq!(memo.failures(), 2);
        ask("d", t0 + UNDECODABLE_RETRY, corrupt());
        assert_eq!(memo.failures(), 3, "a failure that is retried and fails again is remembered again");
    }

    /// A file that cannot be read is not a file that does not decode, and the process's memo does not remember it (R35):
    /// a directory and a missing file are `Unread` through the real lookup, asked again every time, and nothing is
    /// recorded under their key. (A mutant that took a refused read for a failed decode would remember both.)
    #[test]
    fn a_path_that_cannot_be_read_is_unread_and_not_remembered() {
        let dir = lcc_testkit::TempDir::new("lc-files-film-unread");
        let options = LoadOptions::default();
        let subdir = dir.path().join("d.dng");
        std::fs::create_dir(&subdir).unwrap();
        let sub = subdir.to_string_lossy().into_owned();
        let missing = dir.path().join("missing.dng").to_string_lossy().into_owned();
        let key = |p: &str| file_stamp(p).map(|stamp| known_film_key(p, stamp, &options, crate::camera_profiles::cache_key()));
        for _ in 0..2 {
            assert_eq!(film_inputs_lookup(&sub, options.clone()), FilmLookup::Unread, "a directory");
            assert_eq!(film_inputs_lookup(&missing, options.clone()), FilmLookup::Unread, "a file that is not there");
            assert_eq!(film_inputs_of(&sub, options.clone()), None);
        }
        let key = key(&sub).expect("a directory can be statted");
        assert!(!known_film().holds(&key), "a refused read is not remembered");
        assert_eq!(file_stamp(&missing), None, "a file that is not there has no stamp, so no key");
    }

    /// What is remembered is remembered from when the lookup came back, not from when it was asked (R-A11): a lookup that
    /// waited a long time for memory, or decoded for longer than the interval, is as fresh when it arrives as any other.
    /// The clock is the test's: the lookup moves it by two intervals and the failure it brings is believed for one from
    /// there, at an ask of the same moment. (An answer under a stamp that cannot tell rewrites apart ages the same way.)
    #[test]
    fn what_is_remembered_is_remembered_from_when_the_lookup_came_back() {
        let t0 = std::time::Instant::now();
        for (what, tells_rewrites, found) in [("a failure", true, corrupt()), ("an answer the stamp cannot vouch for", false, a_raw())] {
            let memo = FilmMemo::default();
            let now = std::cell::Cell::new(t0);
            let looks = std::cell::Cell::new(0u32);
            let slow = || {
                looks.set(looks.get() + 1);
                now.set(now.get() + 2 * UNDECODABLE_RETRY);
                found.clone()
            };
            let clock = || now.get();
            assert_eq!(film_inputs_remembered(&memo, 8, "k".into(), tells_rewrites, clock, || true, slow), found, "{what}");
            // asked again at the moment it came back: believed, not looked at again
            assert_eq!(film_inputs_remembered(&memo, 8, "k".into(), tells_rewrites, clock, || true, slow), found, "{what}");
            assert_eq!(looks.get(), 1, "{what}: a lookup that took two intervals is not expired when it arrives");
            // and an interval after it came back it is asked again
            now.set(now.get() + UNDECODABLE_RETRY);
            film_inputs_remembered(&memo, 8, "k".into(), tells_rewrites, clock, || true, slow);
            assert_eq!(looks.get(), 2, "{what}: an interval after it came back");
        }
    }

    /// The interval a failure is believed for is a minute, said in seconds and not in the constant's own terms: just
    /// inside it (to the nanosecond) the file is not read again, at it and after it is, and a failure from a moment ago is
    /// believed (so a retry window of a second would not pass). The same at, below and above for what the stamp cannot vouch for.
    #[test]
    fn a_failure_is_believed_for_a_minute() {
        let second = std::time::Duration::from_secs(1);
        let t0 = std::time::Instant::now();
        for (what, tells_rewrites, found) in [("a failure", true, corrupt()), ("an answer without a stamp", false, a_raw())] {
            let memo = FilmMemo::default();
            let looks = std::cell::Cell::new(0u32);
            let ask =
                |at: std::time::Instant| film_inputs_remembered(&memo, 8, "k".into(), tells_rewrites, || at, || true, counted(&looks, found.clone()));
            ask(t0);
            for believed in [t0, t0 + second, t0 + 30 * second, t0 + 60 * second - std::time::Duration::from_nanos(1)] {
                ask(believed);
                assert_eq!(looks.get(), 1, "{what}: believed at {:?}", believed.duration_since(t0));
            }
            ask(t0 + 60 * second);
            assert_eq!(looks.get(), 2, "{what}: asked again at a minute");
            ask(t0 + 60 * second + 61 * second);
            assert_eq!(looks.get(), 3, "{what}: and after");
        }
        // an answer under a stamp that tells rewrites apart is not asked again at any time
        let memo = FilmMemo::default();
        let looks = std::cell::Cell::new(0u32);
        for secs in [0u64, 59, 60, 61, 3600, 86_400 * 365] {
            let at = t0 + std::time::Duration::from_secs(secs);
            film_inputs_remembered(&memo, 8, "k".into(), true, || at, || true, counted(&looks, a_raw()));
        }
        assert_eq!(looks.get(), 1, "an answer under an exact stamp is good until the stamp changes");
    }

    /// The memo holds 4096 files and the 4097th empties it: said in files, not in the constant's own terms (at 4095 and
    /// at 4096 every one is kept; the next one starts the memo again and is the only one kept). Cheap: no file is read.
    #[test]
    fn the_film_input_memo_holds_four_thousand_and_ninety_six_files() {
        let memo = FilmMemo::default();
        let t0 = std::time::Instant::now();
        let ask = |i: usize| film_inputs_remembered(&memo, MAX_KNOWN_FILM_INPUTS, format!("file {i}"), true, || t0, || true, a_raw);
        for i in 0..4095 {
            ask(i);
        }
        assert_eq!(memo.len(), 4095, "below the cap, none is lost");
        ask(4095);
        assert_eq!(memo.len(), 4096, "at the cap, none is lost");
        ask(4096);
        assert_eq!(memo.len(), 1, "one past the cap: the memo starts again");
        assert!(memo.holds("file 4096") && !memo.holds("file 0"));
    }

    /// A file replaced between the stat that made the key and the read is answered, and not remembered under the stamp it
    /// had before, through the real lookup (the guard is the lookup's own `current`: R-B41). The window is made by the
    /// lookup's seam: the file is rewritten (junk of another size) after it has been statted. A file left alone is
    /// remembered (a control, so the test fails for a lookup that remembers nothing too).
    #[test]
    fn a_file_replaced_while_the_real_lookup_reads_it_is_not_remembered_under_the_stamp_it_had() {
        let dir = lcc_testkit::TempDir::new("lc-files-film-replaced");
        let path = dir.path().join("a.png");
        let png = lcc_codecs::encode_png(&EncodeImage::new(8, 8, 3, Samples::U8(&[90u8; 8 * 8 * 3])), &EncodeMeta::default()).unwrap();
        std::fs::write(&path, &png).unwrap();
        let p = path.to_string_lossy().into_owned();
        let options = LoadOptions::default();
        let old_key = known_film_key(&p, file_stamp(&p).unwrap(), &options, 7);
        let memo = FilmMemo::default();
        let found = film_inputs_lookup_with(&memo, &p, options.clone(), 7, std::time::Instant::now, || std::fs::write(&path, [0u8; 64]).unwrap());
        assert!(matches!(found, FilmLookup::Undecodable(_)), "the answer is for the file as it was read: {found:?}");
        assert!(!memo.holds(&old_key), "and is not remembered under the stamp of the file it replaced");
        assert_eq!(memo.len(), 0, "nor under any");
        assert_eq!(memo.failures(), 0, "a failure that was not remembered is not counted");
        // the control: the same lookup of a file nobody touches is remembered
        std::fs::write(&path, &png).unwrap();
        film_inputs_lookup_with(&memo, &p, options.clone(), 7, std::time::Instant::now, || {});
        assert_eq!(memo.len(), 1, "a file left alone is remembered");
    }

    /// An answer is good until the file changes, and where the filesystem gives no modification time (or one before 1970)
    /// "until the file changes" cannot be seen (R-B11): there the answer is believed for the interval only, then the file is
    /// read again. Through the real lookup, with a clock of the test's: a rewrite at the same size, under another time
    /// before 1970, is not seen inside the interval and is at it. A file with a time is the control: a rewrite put back
    /// under the same time is not read again at any distance, a rewrite under another time is read at once.
    #[test]
    fn an_answer_under_a_stamp_without_a_time_is_asked_again_after_the_interval() {
        let dir = lcc_testkit::TempDir::new("lc-files-film-stamp-blind");
        let path = dir.path().join("a.png");
        let png = lcc_codecs::encode_png(&EncodeImage::new(8, 8, 3, Samples::U8(&[90u8; 8 * 8 * 3])), &EncodeMeta::default()).unwrap();
        let junk = vec![0u8; png.len()];
        let p = path.to_string_lossy().into_owned();
        let options = LoadOptions::default();
        let day = std::time::Duration::from_secs(86_400);
        let t0 = std::time::Instant::now();
        let now = std::cell::Cell::new(t0);
        let ask = |memo: &FilmMemo| film_inputs_lookup_with(memo, &p, options.clone(), 7, || now.get(), || {});

        assert!(stamp_tells_rewrites(&(10, Some(0))), "a file at the epoch has a time");
        assert!(!stamp_tells_rewrites(&(10, None)), "a file without one has not");

        std::fs::write(&path, &png).unwrap();
        if let Err(e) = set_mtime(&path, std::time::UNIX_EPOCH - day) {
            lcc_testkit::skip!(System, "this filesystem keeps no time before 1970 ({e})");
            return;
        }
        let blind = FilmMemo::default();
        let first = file_stamp(&p).unwrap();
        assert!(!stamp_tells_rewrites(&first), "a time before 1970 is no time: {first:?}");
        assert_eq!(ask(&blind), FilmLookup::NotRaw);
        // the same size, other contents, another time before 1970: the same stamp
        std::fs::write(&path, &junk).unwrap();
        set_mtime(&path, std::time::UNIX_EPOCH - 2 * day).unwrap();
        assert_eq!(file_stamp(&p), Some(first), "the stamp cannot see the rewrite");
        now.set(t0 + std::time::Duration::from_secs(59));
        assert_eq!(ask(&blind), FilmLookup::NotRaw, "inside the interval the old answer stands");
        now.set(t0 + std::time::Duration::from_secs(60));
        assert!(matches!(ask(&blind), FilmLookup::Undecodable(_)), "at the interval the file is read again and found as it is");

        // the control: a time is a stamp that sees a rewrite
        std::fs::write(&path, &png).unwrap();
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        set_mtime(&path, at).unwrap();
        let exact = FilmMemo::default();
        now.set(t0);
        assert!(stamp_tells_rewrites(&file_stamp(&p).unwrap()));
        assert_eq!(ask(&exact), FilmLookup::NotRaw);
        std::fs::write(&path, &junk).unwrap();
        set_mtime(&path, at).unwrap();
        now.set(t0 + 1000 * UNDECODABLE_RETRY);
        assert_eq!(ask(&exact), FilmLookup::NotRaw, "the stamp is as it was, so is the answer, however long after");
        set_mtime(&path, at + std::time::Duration::from_secs(1)).unwrap();
        assert!(matches!(ask(&exact), FilmLookup::Undecodable(_)), "another time is another file, seen at once");
    }

    /// The three ways of having no film inputs are told apart through the real lookup (against a memo of this test's own: the
    /// process's is shared with every other test that asks about a file, so nothing can be asserted of what it counts or
    /// holds): a file that decodes and is not a raw is `NotRaw` (remembered for good), one that does not decode is
    /// `Undecodable` (with the decoder's reason, counted once), a path with nothing to read is `Unread` (neither remembered
    /// nor counted); `film_inputs_of`'s `None` is what `known` makes of each of the three, and only a failure is not settled.
    #[test]
    fn the_lookup_tells_not_a_raw_from_undecodable_from_unread() {
        let dir = lcc_testkit::TempDir::new("lc-files-film-three");
        let options = LoadOptions::default();
        let png = lcc_codecs::encode_png(&EncodeImage::new(8, 8, 3, Samples::U8(&[90u8; 8 * 8 * 3])), &EncodeMeta::default()).unwrap();
        let (plain, junk) = (dir.path().join("a.png"), dir.path().join("b.dng"));
        std::fs::write(&plain, &png).unwrap();
        std::fs::write(&junk, [0u8; 64]).unwrap();
        let (plain, junk) = (plain.to_string_lossy().into_owned(), junk.to_string_lossy().into_owned());
        let none = dir.path().join("none.dng").to_string_lossy().into_owned();
        let memo = FilmMemo::default();
        // (a fixed key for the installed profiles: other tests install some at any moment, which would end the entry)
        let ask = |p: &str| film_inputs_lookup_with(&memo, p, options.clone(), 7, std::time::Instant::now, || {});
        assert_eq!(ask(&plain), FilmLookup::NotRaw);
        assert_eq!(memo.failures(), 0, "a file that is not a raw is not a failure");
        let FilmLookup::Undecodable(why) = ask(&junk) else { panic!("junk named like a raw does not decode") };
        assert!(!why.is_empty(), "the decoder's reason is kept");
        assert_eq!(memo.failures(), 1, "the failure was counted, and only it");
        assert_eq!(ask(&none), FilmLookup::Unread);
        assert_eq!(memo.failures(), 1, "a path with nothing to read is not a failure");
        assert_eq!(memo.len(), 2, "the answer and the failure are remembered, the unread path is not");
        assert_eq!(ask(&junk), FilmLookup::Undecodable(why), "asked again inside the interval: the same, from the memo");
        assert_eq!(memo.failures(), 1, "a hit is not a new failure");
        // what each of the three is to a caller that renders without the inputs, and to one that keeps what it made
        let settled = [(a_raw(), true, true), (FilmLookup::NotRaw, false, true), (corrupt(), false, false), (FilmLookup::Unread, false, false)];
        for (what, known, kept) in settled {
            assert_eq!(what.known().is_some(), known, "{what:?}");
            assert_eq!(what.is_settled(), kept, "{what:?}");
        }
        assert_eq!(a_raw().known(), Some((Some(1.5), Some([0.1, 0.2, 0.3]))));
        for p in [&plain, &junk] {
            assert_eq!(film_inputs_of(p, options.clone()), None);
        }
    }

    /// What the film-input memo is keyed by is the file's size and its modification time to the nanosecond: a rewrite at
    /// the same size inside one second is another stamp.
    #[test]
    fn a_files_stamp_is_its_size_and_its_time_to_the_nanosecond() {
        let dir = lcc_testkit::TempDir::new("lc-files-stamp-value");
        let path = dir.path().join("a.bin");
        let p = path.to_string_lossy().into_owned();
        assert_eq!(file_stamp(&*dir.path().join("missing.bin").to_string_lossy()), None, "a file that cannot be statted has no stamp");
        let at = |secs: u64, nanos: u32| std::time::UNIX_EPOCH + std::time::Duration::new(secs, nanos);
        // whether the filesystem kept the time just set (asked of the filesystem, not of the stamp under test)
        let kept = |t: std::time::SystemTime| std::fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|m| m == t);
        std::fs::write(&path, [1u8; 10]).unwrap();
        set_mtime(&path, at(1_700_000_000, 250_000_000)).unwrap();
        if !kept(at(1_700_000_000, 250_000_000)) {
            lcc_testkit::skip!(System, "this filesystem keeps modification times coarser than a quarter second");
            return;
        }
        let first = file_stamp(&p).expect("a file has a stamp");
        assert_eq!(first, (10, Some(1_700_000_000_250_000_000)));
        // a rewrite of the same size, another content, within the same second
        std::fs::write(&path, [2u8; 10]).unwrap();
        set_mtime(&path, at(1_700_000_000, 750_000_000)).unwrap();
        let rewritten = file_stamp(&p).unwrap();
        assert_eq!(rewritten, (10, Some(1_700_000_000_750_000_000)));
        assert_ne!(first, rewritten, "a same-size rewrite inside one second is a new stamp");
        // the stamp is the nanosecond, where the filesystem keeps one; Windows counts time in steps of 100 (`SystemTime` too,
        // so a finer time is rounded before `kept` compares it)
        let step: u32 = if cfg!(windows) { 100 } else { 1 };
        set_mtime(&path, at(1_700_000_000, 750_000_000 + step)).unwrap();
        if kept(at(1_700_000_000, 750_000_000 + step)) {
            assert_eq!(file_stamp(&p), Some((10, Some(1_700_000_000_750_000_000 + u128::from(step)))), "the smallest step later");
        } else {
            lcc_testkit::skip!(System, "this filesystem keeps no time finer than a millisecond");
        }
        // the size is in it too, the time the same
        std::fs::write(&path, [2u8; 11]).unwrap();
        set_mtime(&path, at(1_700_000_000, 750_000_000)).unwrap();
        assert_eq!(file_stamp(&p), Some((11, Some(1_700_000_000_750_000_000))));
    }

    /// A time before 1970 is no time the stamp can hold: it is `None`, which equals itself, so two states of a file at the
    /// same size that both carry one share a stamp (and so a memo key): the answer for the one is served for the other.
    /// Pinned as it is: the filesystems that put a file there are rare and a stamp cannot say more than the time it is given.
    #[test]
    fn a_files_stamp_has_no_time_before_1970_and_matches_every_state_of_that_size() {
        let dir = lcc_testkit::TempDir::new("lc-files-stamp-1970");
        let path = dir.path().join("a.bin");
        let p = path.to_string_lossy().into_owned();
        std::fs::write(&path, [1u8; 10]).unwrap();
        let day = std::time::Duration::from_secs(86_400);
        if let Err(e) = set_mtime(&path, std::time::UNIX_EPOCH - day) {
            lcc_testkit::skip!(System, "this filesystem keeps no time before 1970 ({e})");
            return;
        }
        let early = file_stamp(&p).expect("a file has a stamp");
        assert_eq!(early, (10, None), "no time before 1970");
        // another content at another early time: the same stamp (the memo cannot tell them apart) ...
        std::fs::write(&path, [2u8; 10]).unwrap();
        set_mtime(&path, std::time::UNIX_EPOCH - 2 * day).unwrap();
        assert_eq!(file_stamp(&p), Some(early), "any pre-1970 state of a size is one stamp");
        let options = LoadOptions::default();
        assert_eq!(known_film_key(&p, early, &options, 1), known_film_key(&p, file_stamp(&p).unwrap(), &options, 1));
        // ... but never a stamp of a file that has a time, nor of another size
        set_mtime(&path, std::time::UNIX_EPOCH + day).unwrap();
        assert_ne!(file_stamp(&p), Some(early), "a known time is never the unknown one");
        std::fs::write(&path, [2u8; 12]).unwrap();
        set_mtime(&path, std::time::UNIX_EPOCH - day).unwrap();
        assert_ne!(file_stamp(&p), Some(early), "another size is another stamp");
    }

    /// The memo holds at most [`MAX_KNOWN_FILM_INPUTS`] files, whatever the cap's neighbours do: below it every entry is
    /// kept, at it a held key is replaced in place and nothing goes, and one more new key empties the memo and is the
    /// only one kept. (A cap of nothing keeps only the newest.)
    #[test]
    fn the_film_input_memo_empties_at_its_cap_and_not_a_file_before() {
        let cap = MAX_KNOWN_FILM_INPUTS;
        let mut memo = std::collections::HashMap::new();
        for i in 0..cap - 1 {
            remember_capped(&mut memo, cap, format!("k{i}"), i);
        }
        assert_eq!(memo.len(), cap - 1, "one below the cap, none lost");
        remember_capped(&mut memo, cap, "last".into(), 0);
        assert_eq!((memo.len(), memo.get("k0")), (cap, Some(&0)), "at the cap, none lost");
        remember_capped(&mut memo, cap, "k0".into(), 99);
        assert_eq!((memo.len(), memo.get("k0"), memo.get("last")), (cap, Some(&99), Some(&0)), "a held key is replaced in place at the cap");
        remember_capped(&mut memo, cap, "past".into(), 1);
        assert_eq!(memo.len(), 1, "one past the cap: the memo starts again");
        assert_eq!(memo.get("past"), Some(&1));
        let mut none = std::collections::HashMap::new();
        for k in ["a", "b", "c"] {
            remember_capped(&mut none, 0, k.into(), 1);
            assert_eq!(none.keys().collect::<Vec<_>>(), [&k.to_string()], "a cap of nothing keeps only the newest");
        }
    }

    /// The memo [`film_inputs_of`] fills is bounded in fact, not only by the helper's rule. The exact claims (an undecodable
    /// file is remembered, the oldest are forgotten when it fills, the newest is kept) are made of a memo of this test's
    /// own, through the function the real lookup is made of, with a small cap: the process's memo is shared with every other
    /// test that asks about a file, which fill it and restart it at any moment. Of that one only the bound is asserted.
    #[test]
    fn the_film_inputs_the_loaders_remember_stay_within_the_cap() {
        let dir = lcc_testkit::TempDir::new("lc-files-film-cap");
        let path = dir.path().join("junk.bin");
        std::fs::write(&path, [0u8; 8]).unwrap();
        let p = path.to_string_lossy().into_owned();
        let options = LoadOptions::default();
        let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let memo = FilmMemo::default();
        let cap = 32;
        let held = |key: &str| memo.holds(key);
        let size = || memo.len();
        let (mut first, mut last) = (String::new(), String::new());
        for i in 0..cap + 5 {
            set_mtime(&path, t0 + std::time::Duration::from_secs(i as u64)).unwrap();
            let key = known_film_key(&p, file_stamp(&p).unwrap(), &options, crate::camera_profiles::cache_key());
            // (a file that does not decode: the look is what `film_inputs_of` makes of a file that is not a raw)
            let found = film_inputs_remembered(&memo, cap, key.clone(), true, std::time::Instant::now, || true, corrupt);
            assert_eq!(found, corrupt(), "junk does not decode");
            if i == 0 {
                first.clone_from(&key);
                assert!(held(&first), "an undecodable file is remembered");
            }
            last = key;
            assert!(size() <= cap, "{} entries after {i} files", size());
        }
        assert!(!held(&first), "the first file was forgotten when the memo filled");
        assert!(held(&last), "the newest is kept");

        // the real memo, as `film_inputs_of` fills it: never past its cap, whatever else is filling it
        for i in 0..4u64 {
            set_mtime(&path, t0 + std::time::Duration::from_secs(1_000_000 + i)).unwrap();
            assert_eq!(film_inputs_of(&p, LoadOptions::default()), None, "junk is not a raw");
            let n = known_film().len();
            assert!(n <= MAX_KNOWN_FILM_INPUTS, "{n} entries: more than the cap");
        }
    }

    /// The cap the real lookup keeps its memo to is [`MAX_KNOWN_FILM_INPUTS`] (R33): `film_inputs_lookup` is driven, with real
    /// files, through a memo of this test's own (the process's is shared with every other test that asks about a file, which
    /// fill it and restart it at any moment, so nothing can be asserted of its size), one file past the cap. Every file
    /// is remembered up to the cap, and the one past it starts the memo again. (A cap of `usize::MAX` never starts it again; a cap
    /// of nothing or of a few keeps too few before it does.)
    #[test]
    fn the_real_lookup_keeps_the_cap_it_names() {
        let dir = lcc_testkit::TempDir::new("lc-files-film-real-cap");
        let path = dir.path().join("a.png");
        let png = lcc_codecs::encode_png(&EncodeImage::new(8, 8, 3, Samples::U8(&[90u8; 8 * 8 * 3])), &EncodeMeta::default()).unwrap();
        std::fs::write(&path, &png).unwrap();
        let p = path.to_string_lossy().into_owned();
        let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let memo = FilmMemo::default();
        for i in 0..=MAX_KNOWN_FILM_INPUTS {
            // (one file, a new stamp each time: a new key each time)
            set_mtime(&path, t0 + std::time::Duration::from_secs(i as u64)).unwrap();
            assert_eq!(film_inputs_lookup_in(&memo, &p, LoadOptions::default()), FilmLookup::NotRaw, "a png is not a raw");
            let expected = if i < MAX_KNOWN_FILM_INPUTS { i + 1 } else { 1 };
            assert_eq!(memo.len(), expected, "after {} files", i + 1);
        }
    }

    /// A tiny RGGB DNG whose as-shot white point is `xy` (the tag is stored as doubles, which, unlike the rationals the
    /// writer makes, can hold an infinity: the writer's tag is patched in place, same size, entry type RATIONAL -> DOUBLE).
    fn dng_with_white_point(xy: [f64; 2]) -> Vec<u8> {
        let (w, h) = (64usize, 48usize);
        let raw = lcc_raw::RawImage {
            format: lcc_raw::RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: lcc_raw::RawData::U16((0..w * h).map(|i| 1000 + (i % 97) as u16 * 40).collect()),
            cfa: lcc_raw::Cfa::bayer("RGGB"),
            bits: 14,
            black: lcc_raw::BlackLevel::uniform(512.0),
            white: vec![16000.0],
            active_area: lcc_raw::Rect::new(0, 0, w, h),
            crop: lcc_raw::Rect::new(0, 0, w, h),
            orientation: lcc_raw::Orientation::Normal,
            color: lcc_raw::ColorData {
                illuminant: [21, 0],
                color_matrix: [Some(lcc_raw::Mat3([[0.8, -0.2, -0.05], [-0.45, 1.3, 0.15], [-0.08, 0.22, 0.62]])), None],
                as_shot_white_xy: Some(lcc_color::Xy::new(0.3127, 0.3290)),
                ..Default::default()
            },
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: Default::default(),
            metadata: Default::default(),
            lens_metadata: Default::default(),
        };
        let mut bytes = lcc_raw::write_dng(&raw, &Default::default()).unwrap();
        // the entry: tag 50729 (0xC629), type 5 (RATIONAL), count 2, then the offset of its 16 bytes
        let patched = [true, false].into_iter().any(|little| {
            let tag = if little { 0xC629u16.to_le_bytes() } else { 0xC629u16.to_be_bytes() };
            let (rational, double) = if little { (5u16.to_le_bytes(), 12u16.to_le_bytes()) } else { (5u16.to_be_bytes(), 12u16.to_be_bytes()) };
            let count = if little { 2u32.to_le_bytes() } else { 2u32.to_be_bytes() };
            let mut head = tag.to_vec();
            head.extend_from_slice(&rational);
            head.extend_from_slice(&count);
            let Some(at) = bytes.windows(head.len()).position(|win| win == head.as_slice()) else { return false };
            let Some(off) = bytes.get(at + 8..at + 12).and_then(|b| b.try_into().ok()) else { return false };
            let off = (if little { u32::from_le_bytes(off) } else { u32::from_be_bytes(off) }) as usize;
            if bytes.get(off..off + 16).is_none() {
                return false;
            }
            bytes[at + 2..at + 4].copy_from_slice(&double);
            for (i, v) in xy.iter().enumerate() {
                let b = if little { v.to_le_bytes() } else { v.to_be_bytes() };
                bytes[off + i * 8..off + i * 8 + 8].copy_from_slice(&b);
            }
            true
        });
        assert!(patched, "the white point entry is found in the DNG the writer made");
        bytes
    }

    /// A JPEG whose XMP packet gives the focal length and f-number as written (`exif:FocalLength="…"`).
    fn jpeg_with_lens_numbers(focal: &str, f_number: &str) -> Vec<u8> {
        let xmp = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/" exif:FocalLength="{focal}" exif:FNumber="{f_number}"/></rdf:RDF></x:xmpmeta>"#
        );
        let pixels = [96u8; 12];
        let image = EncodeImage::new(2, 2, 3, Samples::U8(&pixels));
        let meta = EncodeMeta { xmp: Some(&xmp), ..Default::default() };
        lcc_codecs::encode_jpeg(&image, 90, lcc_codecs::ChromaSubsampling::S444, &meta).unwrap()
    }

    /// A focal length or f-number that is finite as a number but past what an `f32` holds (`1e300`: an XMP value, or an
    /// Exif Double) is not kept, and the file still probes: it would otherwise become an infinity, which the catalog
    /// refuses, and one such file would fail the import of every photo in the same run. The boundary is the `f32` the
    /// number rounds to: `f32::MAX` is kept, the first number that rounds past it is not.
    #[test]
    fn a_focal_length_too_large_for_f32_is_not_probed_and_does_not_sink_the_file() {
        // (at: f32::MAX itself; just above it, still rounding down to it; the first double that rounds to infinity)
        let max = f64::from(f32::MAX);
        let overflow = max + 2f64.powi(103);
        assert_eq!(finite_f32(max), Some(f32::MAX));
        assert_eq!(finite_f32(max / 2.0), Some(f32::MAX / 2.0));
        assert_eq!(finite_f32(max + 1e30), Some(f32::MAX), "rounds down to the largest finite value");
        assert_eq!(finite_f32(overflow), None);
        assert_eq!(finite_f32(overflow * 2.0), None);
        assert_eq!(finite_f32(-overflow), None);
        assert_eq!(finite_f32(1e300), None);
        assert_eq!(finite_f32(f64::MAX), None);
        assert_eq!(finite_f32(f64::INFINITY), None);
        assert_eq!(finite_f32(f64::NAN), None);
        assert_eq!(finite_f32(0.0), Some(0.0));
        assert_eq!(finite_f32(50.0), Some(50.0));

        // through the probe, as the import runs it
        let sane = probe_bytes("a.jpg", &jpeg_with_lens_numbers("50", "1.8")).expect("a sane file probes");
        assert_eq!((sane.meta.focal_mm, sane.meta.aperture), (Some(50.0), Some(1.8)));
        for (focal, f_number) in [("1e300", "1e300"), ("1e300", "2.8"), ("50", "1e300"), ("1e39", "1e39")] {
            let info = probe_bytes("a.jpg", &jpeg_with_lens_numbers(focal, f_number)).expect("an absurd lens number still probes");
            let (want_focal, want_f) = (focal.parse::<f32>().ok().filter(|v| v.is_finite()), f_number.parse::<f32>().ok().filter(|v| v.is_finite()));
            assert_eq!((info.meta.focal_mm, info.meta.aperture), (want_focal, want_f), "{focal} / {f_number}");
            assert!(info.meta.focal_mm.is_none_or(f32::is_finite) && info.meta.aperture.is_none_or(f32::is_finite));
        }
        // the largest finite f32 is kept; the first number past it is not
        let at = probe_bytes("a.jpg", &jpeg_with_lens_numbers(&format!("{max:e}"), "2.8")).unwrap();
        assert_eq!(at.meta.focal_mm, Some(f32::MAX));
        let past = probe_bytes("a.jpg", &jpeg_with_lens_numbers(&format!("{overflow:e}"), "2.8")).unwrap();
        assert_eq!(past.meta.focal_mm, None);
        assert_eq!(past.meta.aperture, Some(2.8));
    }

    /// A JPEG whose XMP packet gives the exposure compensation as written (`exif:ExposureBiasValue="…"`).
    fn jpeg_with_exposure_bias(bias: &str) -> Vec<u8> {
        let xmp = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/" exif:ExposureBiasValue="{bias}"/></rdf:RDF></x:xmpmeta>"#
        );
        let pixels = [96u8; 12];
        let image = EncodeImage::new(2, 2, 3, Samples::U8(&pixels));
        let meta = EncodeMeta { xmp: Some(&xmp), ..Default::default() };
        lcc_codecs::encode_jpeg(&image, 90, lcc_codecs::ChromaSubsampling::S444, &meta).unwrap()
    }

    /// An exposure compensation that is a finite number but past what an `f32` holds (`1e300`, an XMP value) is not kept, as
    /// the focal length and f-number are not (R44): it would otherwise be an infinity, which the catalog refuses, and one
    /// such file would fail the import of every photo in the same run. Through the probe, as the import runs it. A number
    /// that is not finite as written (`inf`, `NaN`) is not kept either; the compensations a camera writes are.
    #[test]
    fn an_exposure_compensation_too_large_for_f32_is_not_probed_and_does_not_sink_the_file() {
        for bias in ["-0.67", "0", "3", "1e38"] {
            let kept = probe_bytes("a.jpg", &jpeg_with_exposure_bias(bias)).expect("a sane compensation probes");
            assert_eq!(kept.meta.exposure_bias, bias.parse::<f32>().ok(), "{bias}");
        }
        for bias in ["1e300", "-1e300", "1e39", "-1e39", "inf", "-inf", "NaN"] {
            let info = probe_bytes("a.jpg", &jpeg_with_exposure_bias(bias)).expect("an absurd compensation still probes");
            assert_eq!(info.meta.exposure_bias, None, "{bias}: not kept");
        }
    }

    /// A tiny raw with `metadata`, what [`shot_of`] is asked about.
    fn raw_with_metadata(metadata: lcc_meta::Metadata) -> lcc_raw::RawImage {
        let (w, h) = (8usize, 8usize);
        lcc_raw::RawImage {
            format: lcc_raw::RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: lcc_raw::RawData::U16((0..w * h).map(|i| 1000 + (i % 7) as u16 * 40).collect()),
            cfa: lcc_raw::Cfa::bayer("RGGB"),
            bits: 14,
            black: lcc_raw::BlackLevel::uniform(512.0),
            white: vec![16000.0],
            active_area: lcc_raw::Rect::new(0, 0, w, h),
            crop: lcc_raw::Rect::new(0, 0, w, h),
            orientation: lcc_raw::Orientation::Normal,
            color: Default::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: Default::default(),
            metadata,
            lens_metadata: Default::default(),
        }
    }

    /// What a raw tells the sensor maps keeps its f-number as a finite `f32` (R44): a Double-typed `1e300`, or an infinity or
    /// NaN, is no f-number (it would be an infinity once narrowed, and the map file the shot is written into refuses it), while
    /// the largest `f32` and an ordinary f-number are kept.
    #[test]
    fn the_f_number_a_shot_keeps_is_finite() {
        let shot = |f_number: Option<f64>| shot_of(&raw_with_metadata(lcc_meta::Metadata { f_number, ..Default::default() })).f_number;
        let max = f64::from(f32::MAX);
        assert_eq!(shot(None), None);
        assert_eq!(shot(Some(2.8)), Some(2.8f32));
        assert_eq!(shot(Some(max)), Some(f32::MAX), "the largest f32 is kept");
        for absurd in [max + 2f64.powi(103), 1e300, -1e300, f64::MAX, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            assert_eq!(shot(Some(absurd)), None, "{absurd}");
        }
    }

    /// A white balance the catalog would refuse (an infinite or NaN number) is not kept: one such file would otherwise
    /// fail the import of every photo imported with it (the catalog refuses the whole operation).
    #[test]
    fn a_non_finite_as_shot_white_balance_is_not_probed() {
        assert_eq!(finite_wb((5500.0, 3.0)), Some((5500.0, 3.0)));
        assert_eq!(finite_wb((0.0, 0.0)), Some((0.0, 0.0)));
        assert_eq!(finite_wb((-2000.0, -150.0)), Some((-2000.0, -150.0)));
        for bad in [
            (f64::INFINITY, 0.0),
            (f64::NEG_INFINITY, 0.0),
            (f64::NAN, 0.0),
            (5500.0, f64::NAN),
            (5500.0, f64::INFINITY),
            (5500.0, f64::NEG_INFINITY),
            (f64::NAN, f64::NAN),
        ] {
            assert_eq!(finite_wb(bad), None, "{bad:?}");
        }
        // a sane white point probes with its balance; a hostile one still probes, and counts as not stated (the balance
        // is daylight's, D65)
        let ok = probe_bytes("a.dng", &dng_with_white_point([0.3127, 0.3290])).expect("the DNG probes");
        let wb = ok.as_shot_wb.expect("a finite white point gives a balance");
        assert!(wb.0.is_finite() && wb.1.is_finite(), "{wb:?}");
        for hostile in [[f64::INFINITY, 0.3290], [0.3127, f64::INFINITY], [f64::INFINITY, f64::INFINITY]] {
            let info = probe_bytes("a.dng", &dng_with_white_point(hostile)).expect("a hostile white point still probes");
            let (kelvin, tint) = info.as_shot_wb.expect("a file that states no usable white has daylight's");
            assert!((kelvin - 6500.0).abs() < 50.0 && tint.is_finite(), "{hostile:?}: {kelvin} {tint}");
            assert_eq!(info.kind, MediaKind::Raw);
        }
    }

    /// A clip is the same to the catalog whichever way it was probed: the bytes (web) and the file (native) share the
    /// file facts and the "no source colour to read" record, so the background colour scan has nothing to do for it.
    #[test]
    fn a_clip_probes_alike_from_bytes_and_from_its_file() {
        let dir = lcc_testkit::TempDir::new("lc-files-clip-parity");
        let bytes = b"not a container, only some bytes of a clip".to_vec();
        let path = dir.path().join("a.mov");
        std::fs::write(&path, &bytes).unwrap();
        let from_file = probe_video_file(&path).expect("a clip whose container cannot be read still probes");
        let from_bytes = probe_bytes("a.mov", &bytes).expect("so does its bytes");
        assert_eq!(from_file.meta.source_colour, from_bytes.meta.source_colour);
        assert_eq!(from_file.meta.source_colour, Some(lcc_meta::SourceColour::nothing_found()), "looked at, nothing found");
        assert_eq!(
            (from_file.content_hash, from_file.sha1, from_file.file_size),
            (from_bytes.content_hash.clone(), from_bytes.sha1.clone(), bytes.len() as u64)
        );
        assert_eq!((from_file.kind, from_file.format.as_str()), (MediaKind::Video, "MOV"));
        assert_eq!(from_bytes.sha1.as_deref(), Some(lcc_hash::sha1_bytes(&bytes).to_hex().as_str()), "the streamed hash is the bytes' hash");
    }

    /// A clip is read as a plain file only: a pipe named like a clip is refused, not waited for, and a folder is refused.
    #[cfg(unix)]
    #[test]
    fn a_clip_probe_reads_plain_files_only() {
        let dir = lcc_testkit::TempDir::new("lc-files-clip-plain");
        let fifo = fifo_named(&dir, "a.mov");
        let r = within_5s("probing a FIFO named like a clip", move || probe_video_file(std::path::Path::new(&fifo)));
        assert!(r.is_err(), "{r:?}");
        let subdir = dir.path().join("b.mp4");
        std::fs::create_dir(&subdir).unwrap();
        assert!(probe_video_file(&subdir).is_err());
        assert!(probe_video_file(&dir.path().join("missing.mp4")).is_err());
        // a link to a clip is the clip
        let real = dir.path().join("real.mp4");
        std::fs::write(&real, b"0123456789").unwrap();
        let link = dir.path().join("link.mp4");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(probe_video_file(&link).expect("a link to a clip probes").file_size, 10);
    }

    fn set_mtime(path: &std::path::Path, to: std::time::SystemTime) -> std::io::Result<()> {
        std::fs::File::options().write(true).open(path)?.set_modified(to)
    }

    /// The time a probe records is the file's before it was read: a file rewritten at the same size while it is read has
    /// another time by the next scan, so its probe (the old bytes' hash and facts) is not reused.
    #[test]
    fn a_rewrite_during_the_probe_is_seen_as_a_change_by_the_next_scan() {
        let dir = lcc_testkit::TempDir::new("lc-files-stamp-order");
        let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let flat = vec![90u8; 8 * 8 * 3];
        let png = lcc_codecs::encode_png(&EncodeImage::new(8, 8, 3, Samples::U8(&flat)), &EncodeMeta::default()).unwrap();
        // a still and a clip: both are stamped before they are read
        for (name, content, rewrite) in [("a.png", png.clone(), png.clone()), ("a.mov", vec![1u8; 4096], vec![2u8; 4096])] {
            let path = dir.path().join(name);
            std::fs::write(&path, &content).unwrap();
            set_mtime(&path, t0).unwrap();
            let p = path.to_string_lossy().into_owned();
            let before = file_modified(&p);
            let rewriting = (path.clone(), rewrite);
            let info = probe_file(&p, move || {
                // (the same size, a later time: what an editor saving in place leaves)
                std::fs::write(&rewriting.0, &rewriting.1).unwrap();
                set_mtime(&rewriting.0, t0 + std::time::Duration::from_secs(5)).unwrap();
            })
            .expect("the file probes");
            assert_eq!(info.file_modified, before, "{name}: the time is the one before the rewrite");
            assert_ne!(file_modified(&p), before, "{name}: the file has another time now");
            assert!(!probe_still_valid(&p, &info), "{name}: so the probe is not reused");
            // and an undisturbed probe is reusable
            let again = probe_file(&p, || {}).expect("probes again");
            assert!(probe_still_valid(&p, &again), "{name}");
        }
    }

    /// The browse probe (a sparse read, no hashes) records the file's time from before the read too: a raw rewritten at
    /// the same size while it is read has another time by the next scan, so its probe is not reused.
    #[test]
    fn a_rewrite_during_the_browse_probe_is_seen_as_a_change_by_the_next_scan() {
        let dir = lcc_testkit::TempDir::new("lc-files-browse-stamp-order");
        let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let (_, full) = fs_hooks();
        // a raw past the sparse read's minimum (read sparsely) and a small one (the whole-file fallback)
        for (name, (w, h)) in [("big.dng", (1024usize, 1100usize)), ("small.dng", (64, 48))] {
            let dng = |seed: u16| {
                crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", crate::tests_browse_hashes::noise(w * h, seed), None, Default::default())
            };
            // (the rewrite writes the same bytes: what counts is the time it leaves)
            let content = dng(300);
            let rewrite = content.clone();
            assert_eq!(content.len(), rewrite.len(), "{name}: the same size");
            let path = dir.path().join(name);
            std::fs::write(&path, &content).unwrap();
            set_mtime(&path, t0).unwrap();
            let p = path.to_string_lossy().into_owned();
            let before = file_modified(&p);
            let rewriting = path.clone();
            let info = browse_probe_file(&p, &full, move || {
                std::fs::write(&rewriting, &rewrite).unwrap();
                set_mtime(&rewriting, t0 + std::time::Duration::from_secs(5)).unwrap();
            })
            .expect("the raw probes");
            // (the sparse read hashes nothing; the whole-file fallback keeps the hash of the bytes it read, under the
            // older time, so that probe is not reused either)
            assert_eq!(info.content_hash.is_some(), name == "small.dng", "{name}: hashed only when read whole");
            assert_eq!(info.file_modified, before, "{name}: the time is the one before the rewrite");
            assert_ne!(file_modified(&p), before, "{name}: the file has another time now");
            assert!(!probe_still_valid(&p, &info), "{name}: so the probe is not reused");
            let again = browse_probe_file(&p, &full, || {}).expect("probes again");
            assert!(probe_still_valid(&p, &again), "{name}");
        }
    }

    /// What makes a probe reusable at the next scan: a plain file (a link to one counts), the size it had, the
    /// modification time it had (to the second: documented), and a time that is known.
    #[test]
    fn a_probe_is_reused_only_for_the_file_it_described() {
        let dir = lcc_testkit::TempDir::new("lc-files-probe-valid");
        let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let path = dir.path().join("a.jpg");
        std::fs::write(&path, [0u8; 10]).unwrap();
        set_mtime(&path, t0).unwrap();
        let p = path.to_string_lossy().into_owned();
        let probed = |size: u64, at: Option<String>| ProbeInfo { file_size: size, file_modified: at, ..ProbeInfo::default() };
        let recorded = file_modified(&p);
        assert!(recorded.is_some());
        assert!(probe_still_valid(&p, &probed(10, recorded.clone())));

        // a folder that happens to report the recorded size and time is not the file
        let sub = dir.path().join("folder.jpg");
        std::fs::create_dir(&sub).unwrap();
        let sp = sub.to_string_lossy().into_owned();
        let folder_len = std::fs::metadata(&sub).unwrap().len();
        assert!(!probe_still_valid(&sp, &probed(folder_len, file_modified(&sp))), "a folder is never a probed file");

        // the file grown, or shrunk
        std::fs::write(&path, [0u8; 12]).unwrap();
        set_mtime(&path, t0).unwrap();
        assert!(!probe_still_valid(&p, &probed(10, recorded.clone())), "grown");
        assert!(probe_still_valid(&p, &probed(12, recorded.clone())), "the new size at the same time");
        assert!(!probe_still_valid(&p, &probed(13, recorded.clone())), "shrunk since");

        // a time later than the recorded one, or earlier
        set_mtime(&path, t0 + std::time::Duration::from_secs(60)).unwrap();
        assert!(!probe_still_valid(&p, &probed(12, recorded.clone())), "modified after the probe");
        set_mtime(&path, t0 - std::time::Duration::from_secs(60)).unwrap();
        assert!(!probe_still_valid(&p, &probed(12, recorded.clone())), "modified time before the recorded one");

        // the same second is the same time: a rewrite within it is accepted (the probe records whole seconds)
        set_mtime(&path, t0 + std::time::Duration::from_millis(500)).unwrap();
        assert!(probe_still_valid(&p, &probed(12, recorded.clone())), "within the second");

        // a link to the file is the file
        #[cfg(unix)]
        {
            set_mtime(&path, t0).unwrap();
            let link = dir.path().join("link.jpg");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            let lp = link.to_string_lossy().into_owned();
            assert!(probe_still_valid(&lp, &probed(12, file_modified(&lp))), "a link to a file");
        }

        // a time before 1970 is no time the probe can record: the file counts as changed (re-probed, never wrong)
        match set_mtime(&path, std::time::UNIX_EPOCH - std::time::Duration::from_secs(86_400)) {
            Ok(()) => {
                assert_eq!(file_modified(&p), None);
                assert!(!probe_still_valid(&p, &probed(12, recorded.clone())));
                assert!(!probe_still_valid(&p, &probed(12, None)), "nothing recorded, nothing known now");
            }
            Err(e) => lcc_testkit::skip!(System, "this filesystem keeps no time before 1970 ({e})"),
        }
    }

    /// A TIFF-family raw whose preview the planner locates: the JPEG strip is padded past the plan's header (so IFD0's table
    /// is out of the header's reach and a range must be named) by `pad` more bytes, and `tail` bytes of sensor strip follow.
    fn planned_dng(pad: usize, tail: usize) -> Vec<u8> {
        let (w, h) = (48u32, 32u32);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 29 % 241) as u8).collect();
        let img = EncodeImage::new(w, h, 3, Samples::U8(&rgb));
        let mut strip = encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
        strip.extend(std::iter::repeat_n(0u8, PLAN_PREFIX as usize + pad));
        tiff_with_preview_strip(&strip, tail, Fixture { dng: true, ..Default::default() })
    }

    /// What the plan asks of a file in total: the bytes it holds (the header it starts from) plus the ranges it names, as
    /// the most the planner route has to weigh against the file's length, found by asking the planner the way the route does.
    fn plan_demand(file: &[u8]) -> u64 {
        let total = file.len() as u64;
        let mut buf = vec![0u8; file.len()];
        let head = PLAN_PREFIX.min(total) as usize;
        buf[..head].copy_from_slice(&file[..head]);
        let mut loaded = lcc_raw::sparse::Ranges::new();
        loaded.insert(0, head as u64);
        let mut most = 0;
        for _ in 0..MAX_PREVIEW_PLAN_ROUNDS {
            match lcc_raw::sparse::preview_plan(&buf, &loaded) {
                lcc_raw::sparse::HeaderPlan::Need(ranges) => {
                    most = most.max(loaded.total() + ranges.total());
                    for &(a, b) in ranges.spans() {
                        buf[a as usize..b as usize].copy_from_slice(&file[a as usize..b as usize]);
                    }
                    loaded.extend(ranges.spans().iter().copied());
                }
                lcc_raw::sparse::HeaderPlan::Ready => return most,
                lcc_raw::sparse::HeaderPlan::Whole(_) => panic!("the fixture is a plan the planner can answer"),
            }
        }
        panic!("the fixture's plan does not settle in {MAX_PREVIEW_PLAN_ROUNDS} rounds");
    }

    /// A plan that asks for more than six tenths of the file is given up for the whole-file read, one that asks for exactly
    /// six tenths is not. The same structure is made longer, by sensor data the plan never reads, until the plan stops being
    /// declined: that file is the one whose length the plan's demand is exactly 6/10 of, which pins both the share and which
    /// side of it the boundary falls on.
    #[test]
    fn a_plan_that_wants_most_of_the_file_is_declined() {
        let dir = lcc_testkit::TempDir::new("lc-files-plan-share");
        let path = dir.path().join("a.dng");
        let path_str = path.to_string_lossy().into_owned();
        let planned = |file: &[u8]| {
            std::fs::write(&path, file).unwrap();
            preview_window(&path_str, 512).expect("a plain file reads").map(|(_, _, read)| {
                assert!(read.planned, "the plan route is what answered: {read:?}");
            })
        };
        // The sensor strip is left unread once it is past the planner's own bulk size (256 KiB: smaller, it is read as a
        // source the preview might be in), and the preview strip is read whole, so a strip of 300 KB is a plan that wants
        // most of a file of 560 KB. Which padding makes the demand a multiple of 6 bytes, so that 6/10 of a file is a whole
        // (and even, as the writer aligns) number of bytes and the boundary itself is a file that can be made.
        const BULK: usize = 256 * 1024;
        let (pad, demand) = (300_000..300_024usize)
            .map(|pad| (pad, plan_demand(&planned_dng(pad, BULK))))
            .find(|(_, demand)| demand % 6 == 0)
            .expect("some padding makes the plan's demand a multiple of 6");
        assert!(planned(&planned_dng(pad, 4 * BULK)).is_some(), "a file far longer than the demand is planned");
        assert!(planned(&planned_dng(pad, BULK)).is_none(), "a file the demand is most of is declined");
        // the smallest sensor strip that leaves the plan kept (the answer only ever turns from declined to planned as the file grows)
        // (in whole words: the writer aligns each strip to two bytes, and an odd strip's padding byte is a byte more the plan asks for)
        let (mut declined, mut kept) = (BULK / 2, 2 * BULK);
        while kept - declined > 1 {
            let mid = (declined + kept) / 2;
            if planned(&planned_dng(pad, 2 * mid)).is_some() { kept = mid } else { declined = mid }
        }
        let (declined, kept) = (planned_dng(pad, 2 * declined), planned_dng(pad, 2 * kept));
        assert_eq!((plan_demand(&declined), plan_demand(&kept)), (demand, demand), "the fixture's demand does not move with its length");
        let (declined, kept) = (declined.len() as u64, kept.len() as u64);
        // (the literal 6 of the documented "six tenths", not the constant: the constant is what is under test)
        assert!(declined * 6 < demand * 10, "a file of {declined} bytes is declined for a demand of {demand}: the demand is more than 6/10 of it");
        assert!(kept * 6 >= demand * 10, "a file of {kept} bytes is kept for a demand of {demand}: the demand is at most 6/10 of it");
        assert_eq!(kept * 6, demand * 10, "the boundary itself is a file that can be made, and the plan is kept at it: `>`, not `>=`");
    }

    /// The planner route is bounded and gives way to the whole-file read (`Ok(None)`) without a panic or an error for a
    /// file too big for it, one with nothing to plan on, and one shorter than the header it starts from.
    #[test]
    fn the_plan_route_declines_what_it_cannot_plan_on() {
        let dir = lcc_testkit::TempDir::new("lc-files-plan-hostile");
        let path = dir.path().join("a.dng");
        let p = path.to_string_lossy().into_owned();

        // past the cap the buffer is never allocated: a sparse file reports its length, holds nothing, and is declined
        {
            let f = std::fs::File::create(&path).unwrap();
            f.set_len(MAX_PREVIEW_PLAN_BYTES + 1).unwrap();
        }

        // The answer alone cannot tell the cap from the planner: a file with nothing to plan on is declined either way. What
        // was allocated can: no buffer of the file's length past the cap, and one at it (the boundary is the cap's side).
        let (r, asked) = asked_during(|| preview_window(&p, 512));
        assert!(matches!(r, Ok(None)), "{r:?}");
        assert_eq!(asked, [("prefix", lcc_raw::PREVIEW_PREFIX as u64)], "no buffer of {} bytes", MAX_PREVIEW_PLAN_BYTES + 1);
        std::fs::File::options().write(true).open(&path).unwrap().set_len(MAX_PREVIEW_PLAN_BYTES).unwrap();
        let (r, asked) = asked_during(|| preview_window(&p, 512));
        assert!(matches!(r, Ok(None)), "{r:?}");
        assert!(asked.contains(&("plan buffer", MAX_PREVIEW_PLAN_BYTES)), "a file of exactly the cap is planned for: {asked:?}");

        // empty, a byte, the header's length less one, exactly, and one more: of zeros and of 0xFF (no format magic)
        let prefix = PLAN_PREFIX as usize;
        for len in [0usize, 1, 3, 15, 16, 4095, 4096, 4097, prefix - 1, prefix, prefix + 1] {
            for fill in [0u8, 0xFF] {
                std::fs::write(&path, vec![fill; len]).unwrap();
                let r = preview_window(&p, 512);
                assert!(matches!(r, Ok(None)), "{len} bytes of {fill:#x}: {r:?}");
            }
        }

        // a real structure cut short at every length around the header's end and inside the first IFD: declined or
        // answered, never an error or a panic
        let whole = planned_dng(0, 4000);
        for len in [4, 7, 8, 9, 15, 16, 100, 4096, 20_000, prefix - 1, prefix, prefix + 1, whole.len() - 1] {
            std::fs::write(&path, &whole[..len]).unwrap();
            let r = preview_window(&p, 512);
            assert!(r.is_ok(), "the first {len} of {} bytes: {r:?}", whole.len());
        }
    }

    /// A RAF header's preview extent as the quick path reads it, next to what `lcc_raw` reads from the same bytes.
    /// The two are known to differ (the engine's reader exists to grow the prefix before the container reader runs):
    /// `lcc_raw` wants the 108-byte header and clamps to the buffer it is given, the engine wants the 92 bytes the two
    /// numbers sit in and reports what the header declares. Where both answer for a buffer that holds the whole
    /// declared range they agree; every other row pins the difference rather than lets it widen.
    #[test]
    fn a_rafs_preview_extent_agrees_with_the_raw_reader_where_it_can() {
        fn raf_header(len: usize, offset: u32, jpeg_len: u32) -> Vec<u8> {
            let mut h = vec![0u8; len];
            let magic = b"FUJIFILMCCD-RAW ";
            h[..len.min(magic.len())].copy_from_slice(&magic[..len.min(magic.len())]);
            if len >= 92 {
                h[84..88].copy_from_slice(&offset.to_be_bytes());
                h[88..92].copy_from_slice(&jpeg_len.to_be_bytes());
            }
            h
        }
        // what lcc_raw's reader says: where the preview ends in the buffer it was given
        let raw_end = |h: &[u8]| lcc_raw::bounded_preview(h).map(|r| r.offset + r.window_len);
        let engine = raf_preview_extent;
        let with_body = |len: usize, offset: u32, jpeg_len: u32| {
            let mut h = raf_header(len, offset, jpeg_len);
            h.resize(len.max(offset as usize + jpeg_len as usize), 0);
            h
        };

        // buffers that hold the whole declared range: the two agree
        for (offset, jpeg_len) in [(160u32, 1000u32), (108, 1), (120, 4096), (1, 1), (20, 8), (107, 5000)] {
            let h = with_body(108, offset, jpeg_len);
            let want = u64::from(offset) + u64::from(jpeg_len);
            assert_eq!(engine(&h), Some(want), "engine: offset {offset} length {jpeg_len}");
            assert_eq!(raw_end(&h), Some(want), "lcc_raw: offset {offset} length {jpeg_len}");
        }
        // a zero offset or a zero length is no preview, whichever of the two it is (not `||` for `&&`)
        for (offset, jpeg_len) in [(0u32, 0u32), (0, 1000), (160, 0)] {
            let h = with_body(160, offset, jpeg_len);
            assert_eq!(engine(&h), None, "engine: offset {offset} length {jpeg_len}");
            assert_eq!(raw_end(&h), None, "lcc_raw: offset {offset} length {jpeg_len}");
        }
        // not a RAF: no magic, a partial magic, nothing
        let mut not_raf = raf_header(160, 160, 1000);
        not_raf[0] = b'X';
        assert_eq!((engine(&not_raf), raw_end(&not_raf)), (None, None));
        assert_eq!((engine(&b"FUJIFILMCCD-RAW"[..14]), raw_end(&b"FUJIFILMCCD-RAW"[..14])), (None, None));
        assert_eq!((engine(&[]), raw_end(&[])), (None, None));

        // DIFFERENCE: the header's length. lcc_raw refuses a buffer under 108 bytes; the engine needs only the 92 that hold the numbers
        for len in [91usize, 92, 100, 107, 108] {
            let h = raf_header(len, 160, 1000);
            let (e, r) = (engine(&h), raw_end(&h));
            if len < 92 {
                assert_eq!((e, r), (None, None), "{len}-byte header: too short for either");
            } else if len < 108 {
                assert_eq!((e, r), (Some(1160), None), "{len}-byte header: the engine reads the numbers, lcc_raw wants 108 bytes");
            } else {
                assert_eq!(e, Some(1160), "{len}-byte header");
                // (the buffer stops at the header: lcc_raw's range reaches past it, so it declines; see the next rows)
                assert_eq!(r, None, "{len}-byte header: the declared range is past the buffer");
            }
        }
        // DIFFERENCE: a buffer that stops inside the declared range. The engine reports the declared end (that is what the
        // prefix is grown to); lcc_raw clamps to what it was given and so answers with the buffer's own end
        let mut cut = raf_header(160, 160, 1000);
        cut.resize(400, 0);
        assert_eq!(engine(&cut), Some(1160));
        assert_eq!(raw_end(&cut), Some(400), "lcc_raw clamps a range that runs past the buffer (it cannot see the rest)");
        // DIFFERENCE: a range beyond a 32-bit sum. The engine adds in 64 bits and reports it (the caller's cap refuses it);
        // lcc_raw has no buffer that holds it and answers None
        let huge = raf_header(160, u32::MAX, u32::MAX);
        assert_eq!(engine(&huge), Some(2 * u64::from(u32::MAX)), "no overflow: the sum is a u64");
        assert_eq!(raw_end(&huge), None);
        let edge = raf_header(160, u32::MAX, 1);
        assert_eq!(engine(&edge), Some(u64::from(u32::MAX) + 1));
        assert_eq!(raw_end(&edge), None);
    }

    /// What the memory gate counts for a file is its own pixels at the route's per-pixel cost: the dearer cost when the
    /// file seems to carry a profile (its `acsp` signature in the first [`ICC_SCAN`] bytes, whole), the cheaper one when
    /// it does not (the signature starting at the last byte scanned, or past it), and the raw's size times its expansion
    /// for a raw whatever its pixels say.
    #[test]
    fn the_load_weight_counts_a_profile_only_within_the_scan() {
        let (w, h) = (1600u32, 1200u32);
        let flat = vec![90u8; (w * h * 3) as usize];
        let png = lcc_codecs::encode_png(&EncodeImage::new(w, h, 3, Samples::U8(&flat)), &EncodeMeta::default()).unwrap();
        let pixels = u64::from(w) * u64::from(h);
        assert!(!png.windows(4).any(|x| x == b"acsp"), "the fixture carries no signature of its own");
        let weight_with_sig_at = |at: Option<usize>| {
            let mut bytes = png.clone();
            bytes.resize(ICC_SCAN + 64, 0);
            if let Some(at) = at {
                bytes[at..at + 4].copy_from_slice(b"acsp");
            }
            (load_weight(&bytes, usize::MAX) as u64, bytes.len() as u64)
        };
        let (plain, len) = weight_with_sig_at(None);
        assert_eq!(plain, len + pixels * DECODE_BYTES_PER_PIXEL, "no profile: the cheap route");
        // the last window of the scan holds the signature whole, one byte later it straddles the end of the scan
        for (at, found) in [(100, true), (ICC_SCAN - 5, true), (ICC_SCAN - 4, true), (ICC_SCAN - 3, false), (ICC_SCAN, false), (ICC_SCAN + 60, false)]
        {
            let (weight, len) = weight_with_sig_at(Some(at));
            let want = if found { CMS_DECODE_BYTES_PER_PIXEL } else { DECODE_BYTES_PER_PIXEL };
            assert_eq!(weight, len + pixels * want, "signature at {at} (the scan ends at {ICC_SCAN}): {}", if found { "found" } else { "not seen" });
        }
        // a file shorter than the scan is scanned to its end
        let mut short = png.clone();
        short.extend_from_slice(b"acsp");
        assert_eq!(
            load_weight(&short, usize::MAX) as u64,
            short.len() as u64 + pixels * CMS_DECODE_BYTES_PER_PIXEL,
            "a signature in the file's last 4 bytes"
        );

        // a raw counts its size times the expansion (3 for a thumbnail, 6 otherwise), however many pixels its header names
        let raf = raf_with_embedded_jpeg(&[0xFF, 0xD8, 0xFF, 0xD9], 1000);
        assert!(lcc_raw::probe(&raf).is_some(), "the fixture is a raw");
        let edge = crate::media::SourceLevel::Thumb.max_edge();
        assert_eq!(load_weight(&raf, edge), raf.len() * 3);
        assert_eq!(load_weight(&raf, edge + 1), raf.len() * 6);
    }

    /// Hostile bytes of every kind a raw or an image arrives as — nothing, one byte, a block of 0xFF or zeros, and a real
    /// header cut at each length around where its fields end — are described or refused by the probe and the loader, never a
    /// panic; and what is empty is refused by both.
    #[test]
    fn hostile_bytes_are_refused_not_crashed_on() {
        let jpeg = {
            let rgb = vec![50u8; 16 * 16 * 3];
            encode_jpeg(&EncodeImage::new(16, 16, 3, Samples::U8(&rgb)), 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap()
        };
        let png = lcc_codecs::encode_png(&EncodeImage::new(16, 16, 3, Samples::U8(&vec![50u8; 16 * 16 * 3])), &EncodeMeta::default()).unwrap();
        let raf = raf_with_embedded_jpeg(&jpeg, 64);
        let dng = planned_dng(0, 64);
        let mut inputs: Vec<(String, Vec<u8>)> = vec![
            ("empty".into(), vec![]),
            ("one byte".into(), vec![0xFF]),
            ("4096 x 0xFF".into(), vec![0xFF; 4096]),
            ("4096 x 0".into(), vec![0; 4096]),
        ];
        for (kind, whole, cuts) in [
            ("RAF", &raf, vec![1usize, 15, 16, 83, 84, 87, 88, 91, 92, 107, 108, 159, 160, 161]),
            ("DNG", &dng, vec![1, 2, 3, 4, 7, 8, 9, 15, 16, 100, 1000, 4096]),
            ("JPEG", &jpeg, vec![1, 2, 3, 4, 10, 20, 100]),
            ("PNG", &png, vec![1, 7, 8, 12, 16, 23, 24, 32, 33, 40]),
        ] {
            for cut in cuts {
                inputs.push((format!("{kind} cut at {cut}"), whole[..cut.min(whole.len())].to_vec()));
            }
            inputs.push((format!("{kind} whole"), whole.to_vec()));
        }
        let names = [
            "a.NEF",
            "a.nrw",
            "a.ARW",
            "a.cr2",
            "a.CR3",
            "a.crw",
            "a.DNG",
            "a.RAF",
            "a.rw2",
            "a.ORF",
            "a.pef",
            "a.srw",
            "a.3fr",
            "a.iiq",
            "a.x3f",
            "a.mos",
            "a.fff",
            "a.gpr",
            "a.fits",
            "a.jpg",
            "a.png",
            "a.tif",
            "a.heic",
            "a.psd",
            "a.webp",
            "a.bmp",
            "a.gif",
            "noextension",
            "",
        ];
        // `lcc_codecs` catches a decoder's panic and answers it as an error: that is a crash the user was spared, not a
        // refusal, and it is a bug to fix. The probe and the loader hand their callers text, so the error's type
        // (`lcc_codecs::Error::is_caught_panic`) is gone by here: what survives is the guards' own count of the panics they
        // caught (`lcc_codecs::caught_panics`), which moves for every guard of the crate whatever the caller made of the
        // error and whatever it says (a panic one of the engine's own layers hid by turning the error into something else
        // moves it too). It is process-wide, so it is read around each call: another test's decoder that panicked at that
        // moment would fail this one, and that is a bug to see in either.
        fn without_a_caught_panic<T>(what: &str, call: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
            let before = lcc_codecs::caught_panics();
            let r = call();
            assert_eq!(
                lcc_codecs::caught_panics(),
                before,
                "{what}: a decoder panicked and the guard turned it into an error ({:?})",
                r.as_ref().err()
            );
            r
        }
        for (what, bytes) in &inputs {
            for name in names {
                let probed = without_a_caught_panic(&format!("{name:?} with {what}"), || probe_bytes(name, bytes));
                if bytes.is_empty() {
                    assert!(probed.is_err(), "{name:?} with {what}: {probed:?}");
                }
            }
            for edge in [0usize, 1, 64] {
                let loaded = without_a_caught_panic(&format!("load at {edge} px of {what}"), || load_bytes(bytes, edge));
                if bytes.is_empty() {
                    assert!(loaded.is_err(), "load at {edge} px of {what}: refused");
                }
            }
        }
        // the shapes that must also describe themselves: the whole fixtures probe and load
        for (name, whole) in [("a.jpg", &jpeg), ("a.png", &png)] {
            let info = probe_bytes(name, whole).expect("the whole file probes");
            assert_eq!((info.width, info.height), (16, 16), "{name}");
            assert!(load_bytes(whole, 64).is_ok(), "{name}");
        }
    }

    /// A header that fits no preview, and a window that is no image, give no picture (the caller's cue to read the file
    /// whole), whatever the box asked for: nothing, two bytes, a lone JPEG start, a box of 0.
    #[test]
    fn the_quick_preview_gives_no_picture_for_what_is_not_one() {
        let rgb = vec![80u8; 24 * 16 * 3];
        let jpeg = encode_jpeg(&EncodeImage::new(24, 16, 3, Samples::U8(&rgb)), 90, ChromaSubsampling::S420, &EncodeMeta::default()).unwrap();
        for window in [&[][..], &[0xFF, 0xD8][..], &[0xFF][..], &[0u8; 64][..], &jpeg[..jpeg.len() / 2]] {
            for adobe in [false, true] {
                for edge in [0usize, 1, 512] {
                    let r = quick_image_srgb(&[], window, adobe, edge);
                    assert!(r.is_none(), "a {}-byte window, adobe {adobe}, edge {edge}", window.len());
                }
            }
        }
        // a real picture at a box of 0 or 1 comes back no bigger than the box asks for (never a zero-size picture handed on as one)
        for edge in [1usize, 2, 8] {
            let picture = quick_image_srgb(&[], &jpeg, false, edge).expect("a whole JPEG decodes");
            assert!(picture.width.max(picture.height) <= edge.max(1), "edge {edge}: {}x{}", picture.width, picture.height);
            assert!(picture.width > 0 && picture.height > 0);
        }
        let zero = quick_image_srgb(&[], &jpeg, false, 0);
        assert!(zero.is_none_or(|p| p.width > 0 && p.height > 0), "a box of 0 gives no picture or a real one");
    }

    /// A prefix is read from the start of the file, and a file shorter than the size it was said to have is an error (a file
    /// that shrank under us), not a short answer.
    #[test]
    fn a_prefix_of_a_file_that_shrank_is_an_error() {
        let dir = lcc_testkit::TempDir::new("lc-files-prefix-shrunk");
        let path = dir.path().join("a.bin");
        std::fs::write(&path, [9u8; 10]).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let p = path.to_string_lossy();
        assert!(read_prefix_at(&mut file, &p, 15, 20).is_err(), "said to be 20 bytes, is 10");
        assert!(read_prefix_at(&mut file, &p, 10, 20).is_ok());
        assert!(read_prefix_at(&mut file, &p, 10, 10).is_ok(), "and again, the offset is rewound");
    }

    #[test]
    fn a_file_that_names_its_lens_as_unknown_is_given_no_lens_name() {
        let lens = |name: &str| meta_of(&lcc_meta::Metadata { lens_model: Some(name.into()), ..Default::default() }).0.lens;
        assert_eq!(lens("0.0 mm f/0.0"), "");
        assert_eq!(lens(" 0.0 mm f/0.0 "), "");
        assert_eq!(lens("50.0 mm f/1.8"), "50.0 mm f/1.8");
    }

    #[test]
    fn a_packet_that_states_only_make_or_model_leaves_the_other() {
        let read = |make: Option<&str>, model: Option<&str>| {
            let mut m = Meta { camera_make: "Canon".into(), camera_model: "EOS R5".into(), camera: "Canon EOS R5".into(), ..Default::default() };
            let packet = lcc_meta::Metadata { make: make.map(Into::into), model: model.map(Into::into), ..Default::default() };
            camera_from_packet(&mut m, &packet);
            (m.camera_make, m.camera_model)
        };
        assert_eq!(read(None, Some("EOS R6")), ("Canon".into(), "EOS R6".into()));
        assert_eq!(read(Some("Canon Inc."), None), ("Canon Inc.".into(), "EOS R5".into()));
        assert_eq!(read(None, None), ("Canon".into(), "EOS R5".into()));
    }
}

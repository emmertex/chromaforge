//! Convert to DNG: re-encodes raw original as lossless DNG (with XMP) next to it and relinks; undo relinks back to original.

use std::path::Path;

use lcc_catalog::{MediaKind, Op, Source};
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, has_active, has_selection};
use crate::export_warnings::{warnings_of_all, with_warnings};
use crate::io_sched::job::{ByteKind, Side};
use crate::{Result, Session};

/// `<stem>.dng`, then `<stem>-2.dng`, `<stem>-3.dng`… next to `path`.
fn dng_names(path: &str) -> impl Iterator<Item = std::path::PathBuf> {
    let p = Path::new(path);
    let dir = p.parent().unwrap_or(Path::new("")).to_path_buf();
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into());
    (1u64..).map(move |n| if n == 1 { dir.join(format!("{stem}.dng")) } else { dir.join(format!("{stem}-{n}.dng")) })
}

/// Writes lossless DNG for `path` (with `packet` XMP if non-empty) to a temp file, verifies round-trip decode + read-back, then atomically renames.
pub(crate) fn write_dng_for(s: &Session, path: &str, packet: String) -> std::result::Result<String, String> {
    write_dng_with(s.media.file_bytes.as_ref(), path, packet)
}

/// [`write_dng_for`] without session (for worker-thread imports); reports I/O scheduler phases (§5.2).
pub(crate) fn write_dng_with(file_bytes: Option<&crate::merge::ByteReader>, path: &str, packet: String) -> std::result::Result<String, String> {
    write_dng_to(file_bytes, path, packet, &mut dng_names(path))
}

/// [`write_dng_with`], the DNG given the first free name of `names` (a plug-in's `convert.toDng`
/// names one: taken, nothing is written).
pub(crate) fn write_dng_to(
    file_bytes: Option<&crate::merge::ByteReader>,
    path: &str,
    packet: String,
    names: &mut dyn Iterator<Item = std::path::PathBuf>,
) -> std::result::Result<String, String> {
    let bytes = match file_bytes {
        Some(r) => r(path)?,
        None => crate::bounded_read::read_bounded_as(Path::new(path), crate::bounded_read::MAX_MEDIA_BYTES, ByteKind::ReadBack)
            .map_err(|e| format!("{path}: {e}"))?,
    };
    let dng = {
        // pure CPU, between the read of the raw and the write of the DNG
        let _computing = crate::memory::computing();
        let mut raw = crate::raw_decoder::decode(&bytes).map_err(|e| format!("{path}: {e}"))?;
        crate::camera_preview::with_starting_colour(&mut raw, &bytes);
        drop(bytes);
        // the raw's own geometry is written as it is, so its look (a gain table map included) goes with it whole: `write_dng`
        // takes it through `for_picture(ActiveArea)`
        // (a raw whose opcode lists were damaged or too long to be read whole is refused here, `RawError::OpcodesUnread`: the
        // copy would silently lose the opcodes that were not read; nothing is written and the original is untouched)
        let dng = lcc_raw::write_dng(&raw, &lcc_raw::DngWriteOptions { xmp: (!packet.is_empty()).then_some(packet), ..Default::default() })
            .map_err(|e| format!("{path}: {e}"))?;
        check_written(&raw, &dng, path)?;
        dng
    };
    crate::bounded_read::on(Side::Dest);
    let out = lcc_catalog::safe_file::write_new_unique_progress(names, &dng, &JobWrites)
        .map_err(|e| format!("{path}: could not write its DNG ({e}); the raw is kept"))?;
    Ok(out.to_string_lossy().to_string())
}

fn check_written(raw: &lcc_raw::RawImage, dng: &[u8], path: &str) -> std::result::Result<(), String> {
    let back = lcc_raw::decode_unlifted(dng).map_err(|e| format!("{path}: the DNG written for it doesn't decode ({e}); the raw is kept"))?;
    let same = match (&back.data, &raw.data) {
        (lcc_raw::RawData::U16(a), lcc_raw::RawData::U16(b)) => a == b,
        (lcc_raw::RawData::F32(a), lcc_raw::RawData::F32(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits()),
        _ => false,
    };
    if (back.width, back.height, back.cpp) != (raw.width, raw.height, raw.cpp) || !same {
        return Err(format!("{path}: the DNG written for it doesn't hold the same raw data; the raw is kept"));
    }
    Ok(())
}
struct JobWrites;

impl lcc_catalog::safe_file::WriteProgress for JobWrites {
    fn wrote(&self, n: usize) {
        crate::bounded_read::count_bytes(ByteKind::Written, u64::try_from(n).unwrap_or(u64::MAX));
    }

    fn read_back(&self, n: usize) {
        crate::bounded_read::count_bytes(ByteKind::ReadBack, u64::try_from(n).unwrap_or(u64::MAX));
    }

    fn flushing(&self, flush: &mut dyn FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
        crate::bounded_read::on(Side::Dest);
        crate::memory::while_flushing(flush)
    }
}

fn convert(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.convertToDng";
    let ids = s.targets(p)?;
    let mut ops = Vec::new();
    let mut converted = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        let Some(ph) = s.catalog.photo(id).cloned() else { continue };
        let Source::File { path } = &ph.source else {
            skipped.push(json!([id.0, "not a file"]));
            continue;
        };
        if ph.kind != MediaKind::Raw || ph.format.eq_ignore_ascii_case("DNG") || ph.copy_of.is_some() {
            skipped.push(json!([
                id.0,
                if ph.kind != MediaKind::Raw {
                    "not a raw photo"
                } else if ph.copy_of.is_some() {
                    "a virtual copy"
                } else {
                    "already a DNG"
                }
            ]));
            continue;
        }
        let packet = crate::sidecar::sidecar_packet(&ph, &s.catalog);
        match write_dng_for(s, path, packet) {
            Ok(out) => {
                let file_name = Path::new(&out).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let file_size = std::fs::metadata(&out).map_err(|e| bad(C, format!("{out}: could not read converted file size ({e})")))?.len();
                // virtual copies of this photo follow it to the DNG
                for c in s.catalog.photos().filter(|c| c.copy_of == Some(id)) {
                    ops.push(Op::Relink {
                        id: c.id,
                        file_name: file_name.clone(),
                        source: Source::File { path: out.clone() },
                        format: Some("DNG".into()),
                    });
                    ops.push(Op::SetContent {
                        id: c.id,
                        width: c.width,
                        height: c.height,
                        file_size,
                        content_hash: c.content_hash.clone(),
                        preview_only: c.preview_only.clone(),
                        preview_checked: c.preview_checked.clone(),
                    });
                    // the raw's SHA-1 is not the DNG's: dropped, and computed from the DNG later
                    if c.sha1.is_some() {
                        ops.push(Op::SetSha1 { id: c.id, sha1: None });
                    }
                }
                ops.push(Op::Relink { id, file_name, source: Source::File { path: out.clone() }, format: Some("DNG".into()) });
                ops.push(Op::SetContent {
                    id,
                    width: ph.width,
                    height: ph.height,
                    file_size,
                    content_hash: ph.content_hash.clone(),
                    preview_only: ph.preview_only.clone(),
                    preview_checked: ph.preview_checked.clone(),
                });
                if ph.sha1.is_some() {
                    ops.push(Op::SetSha1 { id, sha1: None });
                }
                converted.push(json!({"id": id.0, "path": out, "original": path}));
            }
            Err(e) => skipped.push(json!([id.0, e])),
        }
    }
    if !ops.is_empty() {
        let n = converted.len();
        s.commit(&format!("Convert {n} Photo{} to DNG", if n == 1 { "" } else { "s" }), Op::Batch { ops }).map_err(|e| bad(C, e.to_string()))?;
    }
    Ok(json!({"converted": converted, "skipped": skipped}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "photo.convertToDng",
        "Convert to DNG",
        ["Photo", "File"],
        None,
        "{ids?}: write each raw photo as a lossless DNG next to it (settings embedded) and relink the photo to it; originals are kept → {converted: [{id, path, original}], skipped}",
        has_selection,
        convert
    )]
}

/// Render edit copy next to original (`<name>-Edit.tif`), import, and stack on top; host opens file.
fn edit_external(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.editExternal";
    let mut ids = s.targets(p)?;
    ids.dedup();
    if ids.is_empty() {
        return Err(bad(C, "no active photo"));
    }
    if ids.len() > MAX_EDIT_COPIES {
        return Err(bad(C, format!("{} photos selected: edit at most {MAX_EDIT_COPIES} at a time", ids.len())));
    }
    let space = match super::str_param(p, "colorSpace").unwrap_or("adobeRgb") {
        "srgb" => lcc_pipeline::OutputSpace::Srgb,
        "displayP3" => lcc_pipeline::OutputSpace::DisplayP3,
        "prophoto" | "proPhoto" => lcc_pipeline::OutputSpace::ProPhoto,
        _ => lcc_pipeline::OutputSpace::AdobeRgb,
    };
    let format = match super::str_param(p, "format").unwrap_or("tiff") {
        "tiff" | "tif" => crate::export::ExportFormat::Tiff,
        "psd" => crate::export::ExportFormat::Psd,
        f => return Err(bad(C, format!("format {f:?}: use tiff or psd"))),
    };
    let bit_depth = match p.get("bitDepth").and_then(Value::as_u64).unwrap_or(16) {
        8 => 8,
        16 => 16,
        d => return Err(bad(C, format!("bitDepth {d}: use 8 or 16"))),
    };
    let opts = crate::export::ExportOptions {
        format,
        bit_depth: Some(bit_depth),
        color_space: space,
        naming: "{name}-Edit".into(),
        conflict: crate::export::Conflict::Unique,
        ..Default::default()
    };
    let mut copies = Vec::new();
    for id in ids {
        copies.push(edit_copy(s, p, id, &opts, C)?);
    }
    let new: Vec<lcc_catalog::PhotoId> = copies.iter().filter_map(|c| c["id"].as_u64()).map(lcc_catalog::PhotoId).collect();
    s.selection = crate::Selection { active: new.first().copied(), ids: new };
    let first = copies.first().cloned().unwrap_or(Value::Null);
    // what any copy's render left out without failing
    let warnings = warnings_of_all(&copies);
    Ok(with_warnings(json!({"path": first["path"], "id": first["id"], "original": first["original"], "copies": copies}), &warnings))
}

const MAX_EDIT_COPIES: usize = 50;

fn edit_copy(s: &mut Session, p: &Value, id: lcc_catalog::PhotoId, opts: &crate::export::ExportOptions, cmd: &'static str) -> Result<Value> {
    let ph = s.catalog.photo(id).cloned().ok_or_else(|| bad(cmd, format!("no photo {}", id.0)))?;
    let dir = match &ph.source {
        Source::File { path } => Path::new(path).parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default(),
        Source::Demo { .. } => match super::str_param(p, "dir") {
            Some(d) => d.to_string(),
            None => return Err(bad(cmd, "a generated demo photo has no folder: give `dir`")),
        },
    };
    // the photo's own `-Edit` copies whose file is gone may be written again: the import below relinks them (FX-185)
    let restores = s
        .catalog
        .photos()
        .filter_map(|c| match &c.source {
            Source::File { path } if is_edit_copy_name(&ph.file_name, &dir, path) && !Path::new(path).exists() => Some(path.clone()),
            _ => None,
        })
        .collect();
    // durable and never replacing: the TIFF becomes a library photo the external editor then changes, and a file that
    // appears under the picked name while it renders is left alone
    let write_new = Some(crate::export::write_file_new_durable as crate::export::NewFileWrite);
    let to = crate::export::Destination { dir: dir.clone(), exact: None, write_new, restores, exact_refuses_another_files_sidecar: false };
    let mut replace = |path: &str, _: &[u8]| Err(format!("{path}: an edit copy is only written as a new file"));
    let files = crate::export::export_batch(s, &[id], opts, &to, &mut replace, &|path| Path::new(path).exists()).map_err(|e| bad(cmd, e))?;
    let out = files.iter().find_map(crate::export::FileOutcome::written_path).map(str::to_string).ok_or_else(|| bad(cmd, "nothing was written"))?;
    let warnings = warnings_of_all(&files);
    let r = s.execute("library.import", &json!({"paths": [out]}))?;
    let Some(new) = r["imported"].get(0).and_then(Value::as_u64) else {
        // the render is the same bytes as a copy the library already has (the last one was never changed): that copy
        // is the one to open, and the file just written is an orphan nobody would ever see (upstream #3617), unless
        // import restored a trashed copy by relinking it to this very file
        let existing = r["restored"]
            .get(0)
            .and_then(Value::as_u64)
            .or_else(|| r["duplicates"].get(0).and_then(|d| d["existing"].as_u64()))
            .and_then(|i| s.catalog.photo(lcc_catalog::PhotoId(i)))
            .filter(|p| !p.deleted)
            .and_then(|p| match &p.source {
                // only a copy this command could have made (next to the original, named `<name>-Edit…`: the same
                // bytes alone don't make another photo this one's copy) and whose file is still there
                Source::File { path } if is_edit_copy_name(&ph.file_name, &dir, path) && Path::new(path).is_file() => Some((p.id.0, path.clone())),
                _ => None,
            });
        if existing.as_ref().is_none_or(|(_, path)| *path != out) {
            let _ = std::fs::remove_file(&out);
        }
        return match existing {
            Some((copy, path)) => {
                // as for a new copy, it ends on top of the original's stack and the stack is open, so both show: a
                // restored copy left its stack when it was deleted, and one still in it may be under the original or collapsed
                let shown = s
                    .catalog
                    .stack_of(lcc_catalog::PhotoId(copy))
                    .is_some_and(|st| st.photos.contains(&id) && st.top().is_some_and(|t| t.0 == copy) && !st.collapsed);
                if !shown {
                    stack_on_top(s, copy, id.0);
                }
                Ok(with_warnings(json!({"path": path, "id": copy, "original": id.0}), &warnings))
            }
            None => Err(bad(cmd, "the edit copy could not be added")),
        };
    };
    stack_on_top(s, new, id.0);
    Ok(with_warnings(json!({"path": out, "id": new, "original": id.0}), &warnings))
}

/// Whether `copy` is where and as `edit_copy` names the copy of the photo called `original_name` in `dir`: in `dir`, with a
/// file name that starts with the original's name and `-Edit` (a `-2` for a taken name follows it).
fn is_edit_copy_name(original_name: &str, dir: &str, copy: &str) -> bool {
    let same = |a: &str, b: &str| a.replace('\\', "/").trim_end_matches('/') == b.replace('\\', "/").trim_end_matches('/');
    let copy = Path::new(copy);
    let stem = Path::new(original_name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let copy_stem = copy.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    !stem.is_empty() && copy.parent().is_some_and(|p| same(&p.to_string_lossy(), dir)) && copy_stem.starts_with(&format!("{stem}-Edit"))
}

/// Stack an edit copy on top of its original, expanded so both show.
fn stack_on_top(s: &mut Session, copy: u64, original: u64) {
    let _ = s.execute("stack.group", &json!({"ids": [copy, original], "top": copy, "collapsed": false}));
}

/// The op that brings a photo up to date with what its file is now (`info`, a fresh probe), or
/// `None` when nothing changed. Covers a raw that became decodable (or stopped being: a different
/// file relinked), i.e. a change of [`lcc_catalog::Photo::preview_only`], and a
/// preview-only photo this version hasn't checked yet: its stamp is refreshed so it isn't probed
/// again (see [`lcc_catalog::Photo::preview_checked`]).
pub(crate) fn content_op(id: lcc_catalog::PhotoId, ph: &lcc_catalog::Photo, info: crate::media::ProbeInfo) -> Option<Op> {
    let preview_checked = lcc_catalog::preview_stamp(&info.preview_only);
    let same = info.content_hash == ph.content_hash
        && info.file_size == ph.file_size
        && (info.width, info.height) == (ph.width, ph.height)
        && info.preview_only == ph.preview_only
        && preview_checked == ph.preview_checked;
    (!same).then_some(Op::SetContent {
        id,
        width: info.width,
        height: info.height,
        file_size: info.file_size,
        content_hash: info.content_hash,
        preview_only: info.preview_only,
        preview_checked,
    })
}

/// Whether `m`'s lens is named only by its range, and the file (`src`) has the maker note's name for it.
fn lens_range_only(m: &lcc_catalog::Meta, src: &lcc_catalog::Meta) -> bool {
    src.maker_lens.as_ref().is_some_and(|l| !l.profile_name.is_empty() && l.profile_name == m.lens)
}

/// The first time a photo's original is read: the exposure time and ISO it states replace what the photo has, which came
/// from a catalog and can be rounded (1/13 for the file's 1/14, ISO 80 for its 79).
fn take_exact_exposure(m: &mut lcc_catalog::Meta, src: &lcc_catalog::Meta) {
    if src.exposure_time.is_some() && !src.shutter.is_empty() {
        m.shutter = src.shutter.clone();
        m.exposure_time = src.exposure_time;
    }
    m.iso = src.iso.or(m.iso);
}

/// Ops that fill a photo's empty camera fields (camera, serial, lens, exposure, GPS, capture time) from a fresh probe. What
/// is set stays, but for what [`take_exact_exposure`] says of a photo whose original was never read ([`super::read_originals::never_read`]).
pub(crate) fn fill_missing_meta(id: lcc_catalog::PhotoId, ph: &lcc_catalog::Photo, info: &crate::media::ProbeInfo) -> Vec<Op> {
    let (mut m, src) = (ph.meta.clone(), &info.meta);
    let before = m.clone();
    if m.camera.is_empty() {
        m.camera = src.camera.clone();
    }
    if m.camera_make.is_empty() {
        m.camera_make = src.camera_make.clone();
    }
    if m.camera_model.is_empty() {
        m.camera_model = src.camera_model.clone();
    }
    // A catalog from before Make and Model were kept separately has a label only: once the parts
    // are known, re-derive the label so "Canon Canon IXUS 185" becomes "Canon IXUS 185" (upstream #1618).
    if (before.camera_make.is_empty() || before.camera_model.is_empty()) && (!m.camera_make.is_empty() || !m.camera_model.is_empty()) {
        m.camera = lcc_catalog::camera_label(&m.camera_make, &m.camera_model);
    }
    // a lens named only by its range (from before the maker note's name for it was read, or by a Lightroom catalog) takes
    // that name
    if m.lens.is_empty() || lens_range_only(&m, src) {
        m.lens = src.lens.clone();
        m.maker_lens = src.maker_lens.clone();
    }
    if m.lens_make.is_empty() {
        m.lens_make = src.lens_make.clone();
    }
    // the body's serial keys its sensor maps and the camera body; a photo imported from a Lightroom catalog has only
    // the serial the catalog gives, as its maker serial, which stays
    if m.camera_serial.is_empty() {
        m.camera_serial = src.camera_serial.clone();
    }
    if m.maker_serial.is_empty() {
        m.maker_serial = src.maker_serial.clone();
    }
    m.lens_range = m.lens_range.or(src.lens_range);
    if super::read_originals::never_read(ph) {
        take_exact_exposure(&mut m, src);
    }
    if m.shutter.is_empty() {
        m.shutter = src.shutter.clone();
        m.exposure_time = src.exposure_time;
    } else {
        repair_legacy_shutter(&mut m, src);
    }
    m.focal_mm = m.focal_mm.or(src.focal_mm);
    m.aperture = m.aperture.or(src.aperture);
    m.iso = m.iso.or(src.iso);
    m.image_number = m.image_number.or(src.image_number);
    m.mechanical_shutter_count = m.mechanical_shutter_count.or(src.mechanical_shutter_count);
    if m.camera_notes.is_none() {
        m.camera_notes.clone_from(&src.camera_notes);
    }
    m.flash = m.flash.or(src.flash);
    m.exposure_bias = m.exposure_bias.or(src.exposure_bias);
    m.gps = m.gps.or(src.gps);
    // the camera's focus point: photos imported before it was read get it here
    if m.focus.is_none() {
        m.focus = src.focus.clone();
    }
    let mut ops = Vec::new();
    if m != before {
        ops.push(Op::SetMeta { id, meta: Box::new(m) });
    }
    // a time the photo has only as import's file-date guess ([`lcc_catalog::Photo::captured_fallback`]) gives way to the
    // capture time the file states now (written by an editor after import); a stated or edited time is kept
    // (upstream #3137, without its catalog field)
    let guess = ph.captured.is_some() && ph.captured_stated().is_none();
    if (ph.captured.is_none() || guess) && info.captured.is_some() && info.captured != ph.captured {
        ops.push(Op::SetCaptured { id, captured: info.captured.clone() });
    }
    ops
}

/// Repair only the shutter data an older import wrote (a third-stop time rounded, no exact time kept), keeping a
/// shutter speed set by hand (upstream #1692). `true` when `m` changed.
fn repair_legacy_shutter(m: &mut lcc_catalog::Meta, src: &lcc_catalog::Meta) -> bool {
    if m.exposure_time.is_none()
        && let Some(t) = src.exposure_time
        && (m.shutter.trim() == src.shutter || legacy_shutter_texts(t).iter().flatten().any(|old| m.shutter.trim() == old))
    {
        m.shutter = src.shutter.clone();
        m.exposure_time = Some(t);
        true
    } else {
        false
    }
}

/// The shutter texts imports wrote before the exact exposure time was kept, only for recognising them again: the
/// first import's whole seconds or `1/n` with `n` rounded, and the tenth-of-a-second wording that followed it
/// (`0.4`, `1.3″`, issue #1619).
fn legacy_shutter_texts(t: f64) -> [Option<String>; 2] {
    if !(t.is_finite() && t > 0.0) {
        return [None, None];
    }
    let first = if t >= 1.0 { format!("{t:.0}") } else { format!("1/{:.0}", 1.0 / t) };
    let tenth = if t < 0.3 {
        format!("1/{}", (1.0 / t).round())
    } else if t < 1.0 {
        format!("{}", (t * 10.0).round() / 10.0)
    } else {
        format!("{}\u{2033}", (t * 10.0).round() / 10.0)
    };
    [Some(first), Some(tenth)]
}

/// `lens` as `ph`'s record takes it: only an import starts a photo with a camera's own correction on
/// ([`lcc_develop::EmbeddedLens::on_by_default`]); a record keeps the default it had.
pub(crate) fn with_record_default(mut lens: lcc_develop::EmbeddedLens, ph: &lcc_catalog::Photo) -> lcc_develop::EmbeddedLens {
    lens.on_by_default = ph.embedded_lens.as_deref().is_some_and(|had| had.on_by_default);
    lens
}

/// Ops that give a photo the lens data its file carries now (`info`, a fresh probe), or none when
/// it already has them. A catalog from before the lens data was read at import has none, so such a
/// photo's correction stayed off. When the photo gains lens data that import would have turned on
/// ([`lcc_catalog::Photo::lens_correction_built_in`]) and its develop settings are still what
/// import gave it, the correction is turned on as import would; an edited photo keeps its settings.
/// A camera's own correction is not turned on here: a photo already in the library keeps its setting.
pub(crate) fn lens_ops(id: lcc_catalog::PhotoId, ph: &lcc_catalog::Photo, info: &crate::media::ProbeInfo) -> Vec<Op> {
    if ph.embedded_lens.as_deref() == Some(&crate::files::unread_camera_lens()) {
        // the file can't say yet (still not decodable): the stand-in import gave the photo stays
        if info.embedded_lens.is_none() && info.preview_only.is_some() {
            return Vec::new();
        }
        if stand_in_was_wrong(ph, info.embedded_lens.as_ref(), info.lens_from_file) {
            return drop_stand_in_ops(id, ph, info.embedded_lens);
        }
    }
    let lens = match info.embedded_lens {
        Some(l) => Some(with_record_default(l, ph)),
        // a picked lens the database lacks gives none: the photo's default is not lost with it
        None if ph.develop.optics.lens.is_some() && ph.embedded_lens.as_deref().is_some_and(|l| l.on_by_default) => {
            Some(crate::files::unread_camera_lens())
        }
        None => None,
    };
    if lens == ph.embedded_lens.as_deref().copied() {
        return Vec::new();
    }
    let mut ops = vec![Op::SetEmbeddedLens { id, lens: lens.map(Box::new) }];
    // the photo gains lens data that import would have turned on, and is still as imported
    // (a photo with a default-preset look keeps it: that look is its import state)
    if ph.embedded_lens.is_none()
        && info.embedded_lens.is_some()
        && lcc_catalog::lens_built_in_format(&ph.format)
        && ph.import_look.is_none()
        && !ph.is_edited()
        && !ph.develop.optics.lens_profile
    {
        let mut d = (*ph.develop).clone();
        d.optics.lens_profile = true;
        ops.push(Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "Lens Corrections".into(), edited: ph.edited.clone() });
    }
    ops
}

/// Whether `ph` holds a stand-in record ([`crate::files::unread_camera_lens`]) that its file, now read (`lens`,
/// `from_file`), does not bear out: no correction of the camera's own that starts on (switched off in camera, a lens
/// without it, a cropped image area). A lens the user picked says nothing about the file.
pub(crate) fn stand_in_was_wrong(ph: &lcc_catalog::Photo, lens: Option<&lcc_develop::EmbeddedLens>, from_file: bool) -> bool {
    ph.embedded_lens.as_deref() == Some(&crate::files::unread_camera_lens())
        && ph.develop.optics.lens.is_none()
        && !(from_file && lens.is_some_and(|l| l.on_by_default))
}

/// Ops that replace such a stand-in with what the file says (`lens`, not on by default) and take back the switch it
/// turned on, in the current settings, History, snapshots and the Before view alike. (Import gives no stand-in to a
/// photo whose switch is on for another reason, Lightroom's setting or a default preset.)
pub(crate) fn drop_stand_in_ops(id: lcc_catalog::PhotoId, ph: &lcc_catalog::Photo, lens: Option<lcc_develop::EmbeddedLens>) -> Vec<Op> {
    let off = |settings: &std::sync::Arc<lcc_develop::DevelopSettings>| {
        let mut d = (**settings).clone();
        d.optics.lens_profile = false;
        std::sync::Arc::new(d)
    };
    let lens = lens.map(|l| Box::new(lcc_develop::EmbeddedLens { on_by_default: false, ..l }));
    let mut ops = vec![Op::SetEmbeddedLens { id, lens }];
    if ph.develop.optics.lens_profile {
        ops.push(Op::SetDevelop { id, settings: off(&ph.develop), label: "Lens Corrections".into(), edited: ph.edited.clone() });
    }
    if ph.history.iter().any(|h| h.settings.optics.lens_profile) {
        let history = ph.history.iter().map(|h| lcc_catalog::HistoryStep { settings: off(&h.settings), ..h.clone() }).collect();
        ops.push(Op::SetHistory { id, history });
    }
    if ph.versions.iter().any(|v| v.settings.optics.lens_profile) {
        let versions = ph.versions.iter().map(|v| lcc_catalog::Version { settings: off(&v.settings), ..v.clone() }).collect();
        ops.push(Op::SetVersions { id, versions });
    }
    if let Some(before) = ph.before.as_ref().filter(|b| b.optics.lens_profile) {
        ops.push(Op::SetBefore { id, before: Some(off(before)) });
    }
    ops
}

/// The op that gives a raw the as-shot white balance its file reads now (`info`, a fresh probe), or none when the
/// catalog already has it or the photo is not a raw edited in Kelvin. A raw imported before its camera's matrices
/// gave it a Kelvin scale keeps the relative scale's 6500 / 0 until a decode or Reload reads the file (issue #730).
pub(crate) fn as_shot_wb_op(id: lcc_catalog::PhotoId, ph: &lcc_catalog::Photo, info: &crate::media::ProbeInfo) -> Option<Op> {
    let read = info.as_shot_wb.filter(|(t, tint)| t.is_finite() && tint.is_finite())?;
    (ph.develops_raw() && !ph.relative_wb() && ph.as_shot_wb != Some(read)).then_some(Op::SetAsShotWb { id, wb: Some(read) })
}

/// Which photos a probe's results reach ([`reload_ops`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The photo and the rest of its same-file family: a reload of a virtual copy refreshes its
    /// master and the other copies on that file too, and gives the master the SHA-1 (copies
    /// themselves never take one, [`takes_sha1`]).
    Family,
    /// Only the photo itself: a relink, probed before its [`Op::Relink`] applies. Its family still
    /// names the old file, so none of the new file's facts (content hash, size, dimensions, lens,
    /// white balance, SHA-1) are theirs.
    Target,
}

/// Whether `p` takes a SHA-1 computed from its file: it has none yet, is no virtual copy, is in the
/// library (not in Recently Deleted, not only browsed in a folder: [`lcc_catalog::Photo::in_library`]),
/// and its file is its original (not an Immich link-only photo's preview). The SHA-1 back-fill
/// ([`crate::remote::sha1_pending`]), the Immich back-fill's result and a vignetting calibration's
/// reference ask this too.
pub(crate) fn takes_sha1(p: &lcc_catalog::Photo) -> bool {
    p.sha1.is_none() && p.copy_of.is_none() && p.in_library() && !super::recheck::link_only(p) && matches!(p.source, Source::File { .. })
}

/// Whether the file of `ph` now holds other bytes than its record says (`info`, a fresh probe), by the content hash
/// (a duplicate's `:dup` mark aside). `false` when either side has no hash: nothing says the bytes moved.
fn content_moved(ph: &lcc_catalog::Photo, info: &crate::media::ProbeInfo) -> bool {
    matches!((&ph.content_hash, &info.content_hash), (Some(old), Some(new)) if crate::sync::base_hash(old) != new.as_str())
}

/// The op that keeps `ph`'s SHA-1 naming the bytes its file holds. A photo that [`takes_sha1`] is given the probe's,
/// when that is one ([`lcc_catalog::is_sha1_hex`]; [`Op::SetSha1`] refuses anything else, and one refused op fails its
/// whole batch). A SHA-1 it already has is left alone unless the content moved ([`content_moved`]): the old one then
/// names bytes that are gone, which device sync and Immich would take for this photo's, so it is replaced by the
/// probe's, or dropped for the back-fill to compute. A link-only photo's SHA-1 is its remote original's and stays.
fn sha1_op(ph: &lcc_catalog::Photo, info: &crate::media::ProbeInfo) -> Option<Op> {
    let fresh = info.sha1.as_deref().filter(|h| lcc_catalog::is_sha1_hex(h));
    if takes_sha1(ph) {
        return fresh.map(|h| Op::SetSha1 { id: ph.id, sha1: Some(h.to_string()) });
    }
    let stale = ph.sha1.is_some() && !super::recheck::link_only(ph) && content_moved(ph, info);
    // (a virtual copy takes none of its own: its stale one is only dropped)
    stale.then(|| Op::SetSha1 { id: ph.id, sha1: fresh.filter(|_| ph.copy_of.is_none()).map(str::to_string) })
}

/// The ops that bring photo `id` and its virtual copies up to date with what their file is now
/// (`info`, a fresh probe), appended to `ops`; the photos whose file facts change are appended to
/// `changed`. `reach` says whether the photo's same-file family takes them too ([`Reach`]). Photos
/// given the probe's SHA-1 are appended to `hashed` instead (the caller queues them for the Immich
/// checksum lookup, [`queue_link_check`], once the ops are committed); one given only a SHA-1 is not
/// in `changed`. Read Originals, Reload, the preview-only recheck (`library.recheckPreviewOnly`) and
/// relinking share it.
pub(crate) fn reload_ops(
    cat: &lcc_catalog::Catalog,
    id: lcc_catalog::PhotoId,
    info: &crate::media::ProbeInfo,
    reach: Reach,
    ops: &mut Vec<Op>,
    changed: &mut Vec<lcc_catalog::PhotoId>,
    hashed: &mut Vec<lcc_catalog::PhotoId>,
) {
    let Some(ph) = cat.photo(id) else { return };
    let mut give_sha1 = |p: &lcc_catalog::Photo, ops: &mut Vec<Op>| {
        // (two photos of one family in the same run would otherwise give it twice)
        if !hashed.contains(&p.id)
            && let Some(op) = sha1_op(p, info)
        {
            // (only a SHA-1 that was given is looked up with the server)
            if matches!(op, Op::SetSha1 { sha1: Some(_), .. }) {
                hashed.push(p.id);
            }
            ops.push(op);
        }
    };
    give_sha1(ph, ops);
    // camera fields the catalog lacks (e.g. a raw imported before its format was read) are filled in;
    // nothing already set is overwritten
    let meta_ops = fill_missing_meta(id, ph, info);
    let mut mine: Vec<Op> =
        content_op(id, ph, info.clone()).into_iter().chain(meta_ops).chain(lens_ops(id, ph, info)).chain(as_shot_wb_op(id, ph, info)).collect();
    if !mine.is_empty() {
        ops.append(&mut mine);
        changed.push(id);
    }
    // A selected copy refreshes its same-file family too, but only the explicit target gets missing camera fields
    // above. Relinked copies keep their own file facts, and a relink reaches no one but its target.
    if reach == Reach::Target {
        return;
    }
    for c in cat.photos().filter(|c| c.id != id && shares_reload_source(c, ph)) {
        give_sha1(c, ops);
        // Copies may have independently edited metadata: repair only a recognisable legacy shutter value, not every
        // missing field on the copy (upstream #1692). One imported with a photo whose original was never read has what the
        // catalog said, and gets what the photo itself gets in its place.
        let mut meta = c.meta.clone();
        repair_legacy_shutter(&mut meta, &info.meta);
        if super::read_originals::never_read(c) {
            // (the same file, so the same body; a copy without it would be another body than its master)
            if meta.camera_serial.is_empty() {
                meta.camera_serial = info.meta.camera_serial.clone();
            }
            take_exact_exposure(&mut meta, &info.meta);
            if lens_range_only(&meta, &info.meta) {
                meta.lens = info.meta.lens.clone();
                meta.maker_lens = info.meta.maker_lens.clone();
            }
        }
        let meta_op = (meta != c.meta).then(|| Op::SetMeta { id: c.id, meta: Box::new(meta) });
        let theirs: Vec<Op> =
            content_op(c.id, c, info.clone()).into_iter().chain(meta_op).chain(lens_ops(c.id, c, info)).chain(as_shot_wb_op(c.id, c, info)).collect();
        if !theirs.is_empty() {
            ops.extend(theirs);
            changed.push(c.id);
        }
    }
}

/// Queue photos that just got their SHA-1 ([`reload_ops`]' `hashed`) for the Immich checksum lookup,
/// as the SHA-1 back-fill and import do: `remote.pump` asks each connected server whether it has them.
/// Call it once their ops are committed.
pub(crate) fn queue_link_check(s: &mut Session, hashed: &[lcc_catalog::PhotoId]) {
    #[cfg(not(target_arch = "wasm32"))]
    s.remote.link_queue.extend_from_slice(hashed);
    #[cfg(target_arch = "wasm32")]
    let _ = (s, hashed);
}

/// Copies share probe results only while both the family and the actual file agree.
pub(crate) fn shares_reload_source(a: &lcc_catalog::Photo, b: &lcc_catalog::Photo) -> bool {
    a.copy_of.unwrap_or(a.id) == b.copy_of.unwrap_or(b.id)
        && matches!((&a.source, &b.source), (Source::File { path: a }, Source::File { path: b }) if a == b)
}

/// Re-read photos whose files changed on disk (an external editor saved them): new size,
/// dimensions and content hash (and the SHA-1 when none is known yet), cached sources dropped. The app runs the same steps
/// ([`crate::cmd::reload`]) with the files read on a worker thread. → {reloaded: [ids]}
fn reload(s: &mut Session, p: &Value) -> Result<Value> {
    use crate::cmd::reload as r;
    let items = r::plan(s, p)?;
    let probe = r::file_probe(s);
    let results = r::probe(probe.as_ref(), &items, &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), &|_| {});
    let applied = r::apply(s, items, results)?;
    Ok(r::to_json(&applied))
}

/// Duplicate: copy the file next to itself (`<name>-copy`, never overwriting) and add it with the
/// same settings, metadata, rating, flag, label and albums. → {ids}
fn duplicate(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.duplicate";
    let mut made = Vec::new();
    for id in s.targets(p)? {
        let Some(ph) = s.catalog.photo(id).map(|p| (**p).clone()) else { continue };
        let Source::File { path } = &ph.source else { return Err(bad(C, "a generated demo photo has no file to duplicate")) };
        let src = Path::new(path);
        let stem = src.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into());
        let ext = src.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let dir = src.parent().unwrap_or(Path::new(""));
        let mut dst = dir.join(format!("{stem}-copy{ext}"));
        let mut n = 2;
        while dst.exists() {
            dst = dir.join(format!("{stem}-copy-{n}{ext}"));
            n += 1;
        }
        std::fs::copy(src, &dst).map_err(|e| bad(C, format!("{path}: {e}")))?;
        let new = s.catalog.alloc_photo_id();
        let mut q = ph.clone();
        q.id = new;
        q.source = Source::File { path: dst.to_string_lossy().to_string() };
        q.file_name = dst.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        // the same bytes, but its own photo: no duplicate-content clash, no shared history
        q.content_hash = q.content_hash.map(|h| format!("{h}:dup{}", new.0));
        q.copy_of = None;
        q.copy_name = None;
        q.history.clear();
        q.versions.retain(|v| !v.auto);
        let mut ops = vec![Op::AddPhoto { photo: Box::new(q) }];
        for a in s.catalog.albums().filter(|a| !a.is_smart() && !a.folder && a.photos.contains(&id)) {
            let mut photos = a.photos.clone();
            photos.push(new);
            ops.push(Op::SetAlbumPhotos { id: a.id, photos });
        }
        s.commit("Duplicate", Op::Batch { ops })?;
        made.push(new);
    }
    s.merge_undo(made.len(), "Duplicate");
    if let Some(last) = made.last() {
        s.selection = crate::Selection { ids: made.clone(), active: Some(*last) };
    }
    Ok(json!({"ids": made.iter().map(|i| i.0).collect::<Vec<_>>()}))
}

/// Render to DNG (Lightroom Classic 15.5): see [`crate::render_dng`]. Here all in one go; more
/// than one photo shows in the activity stack and can be cancelled between photos (the copies made
/// until then stay). The desktop app runs the renders on a worker instead.
fn render_to_dng(s: &mut Session, p: &Value) -> Result<Value> {
    let job = crate::render_dng::prepare(s, p)?;
    let n = job.len();
    let task = (n > 1).then(|| s.activity.start("renderDng", "Rendering to DNG", crate::activity::Cancel::Yes));
    let (done, cancelled) = job.run(crate::render_dng::DngWriter::durable(), &mut |i| {
        let Some(t) = &task else { return true };
        t.progress(i as u64, n as u64);
        !t.is_cancelled()
    });
    drop(task);
    crate::render_dng::finish(s, done, cancelled)
}

/// Enabled when a selected photo is a DNG file (asked every frame: only the selection is looked at).
fn has_dng_selection(s: &Session) -> std::result::Result<(), String> {
    let ids = if s.selection.ids.is_empty() { s.selection.active.iter().copied().collect::<Vec<_>>() } else { s.selection.ids.clone() };
    let dngs =
        || ids.iter().filter_map(|id| s.catalog.photo(*id)).filter(|p| matches!(&p.source, Source::File { path } if crate::dng_update::is_dng(path)));
    // (a virtual copy's file is its master's: the update would write the copy's edits into it)
    if dngs().any(|p| p.copy_of.is_none()) {
        Ok(())
    } else if dngs().next().is_some() {
        Err("a virtual copy's file is its master's: select the master".into())
    } else {
        Err("no DNG selected".into())
    }
}

/// Metadata ▸ Update DNG Preview & Metadata: see [`crate::dng_update`]. Here all in one go; the
/// desktop app runs the rewrites on a worker instead.
fn update_dng_preview(s: &mut Session, p: &Value) -> Result<Value> {
    crate::dng_update::run_command(s, p)
}

/// Read and decode the raw file of library photo `id`; returns its path, the raw and the file bytes.
fn decode_photo(s: &Session, id: lcc_catalog::PhotoId) -> std::result::Result<(String, lcc_raw::RawImage, Vec<u8>), String> {
    let ph = s.catalog.photo(id).ok_or_else(|| format!("no photo {}", id.0))?;
    let Source::File { path } = &ph.source else { return Err(format!("photo {} is not a file", id.0)) };
    if !matches!(ph.kind, MediaKind::Raw | MediaKind::Image) {
        return Err(format!("{}: not a raw photo", ph.file_name));
    }
    let bytes = match s.media.file_bytes.as_ref() {
        Some(r) => r(path)?,
        None => crate::bounded_read::read_media(path).map_err(|e| format!("{path}: {e}"))?,
    };
    let raw = crate::raw_decoder::decode(&bytes).map_err(|e| format!("{path}: {e}"))?;
    Ok((path.clone(), raw, bytes))
}

/// Flat-Field Correction: fit a gain map from the reference raw and write each target as `<name>-FlatField.dng`
/// with it in `OpcodeList2`, imported and stacked on its original.
fn flat_field(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.flatField";
    let reference = match p.get("reference") {
        None | Some(Value::Null) => s.active().ok_or_else(|| bad(C, "no flat-field reference: make it the active photo or give `reference`"))?,
        Some(v) => lcc_catalog::PhotoId(v.as_u64().ok_or_else(|| bad(C, "`reference` must be a photo id"))?),
    };
    let ids: Vec<_> = s.targets(p)?.into_iter().filter(|&i| i != reference).collect();
    if ids.is_empty() {
        return Err(bad(C, "select the photos to correct besides the flat-field reference"));
    }
    let (_, ref_raw, _) = decode_photo(s, reference).map_err(|e| bad(C, format!("flat-field reference: {e}")))?;
    let ff = lcc_raw::flatfield::fit(&ref_raw).map_err(|e| bad(C, e.to_string()))?;
    drop(ref_raw);
    let n = ids.len();
    let task = s.activity.start("flatField", "Flat-field correction", crate::activity::Cancel::Yes);
    let mut copies = Vec::new();
    let mut failed = Vec::new();
    let mut cancelled = false;
    for (i, id) in ids.into_iter().enumerate() {
        task.progress(i as u64, n as u64);
        if task.is_cancelled() {
            cancelled = true;
            break;
        }
        let made = (|| -> std::result::Result<String, String> {
            let (path, mut raw, bytes) = decode_photo(s, id)?;
            crate::camera_preview::with_starting_colour(&mut raw, &bytes);
            drop(bytes);
            lcc_raw::flatfield::apply(&ff, &mut raw).map_err(|e| format!("{path}: {e}"))?;
            let dng = lcc_raw::write_dng(&raw, &Default::default()).map_err(|e| format!("{path}: {e}"))?;
            lcc_raw::decode(&dng).map_err(|e| format!("{path}: the corrected DNG doesn't decode ({e})"))?;
            let pp = Path::new(&path);
            let dir = pp.parent().unwrap_or(Path::new("")).to_path_buf();
            let stem = pp.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into());
            let mut names =
                (1u64..).map(|k| if k == 1 { dir.join(format!("{stem}-FlatField.dng")) } else { dir.join(format!("{stem}-FlatField-{k}.dng")) });
            let out = lcc_catalog::safe_file::write_new_unique(&mut names, &dng).map_err(|e| format!("{path}: could not write the DNG ({e})"))?;
            Ok(out.to_string_lossy().to_string())
        })();
        match made {
            Ok(out) => {
                let r = s.execute("library.import", &json!({"paths": [out]}))?;
                match r["imported"].get(0).and_then(Value::as_u64) {
                    Some(new) => {
                        stack_on_top(s, new, id.0);
                        copies.push(json!({"path": out, "id": new, "original": id.0}));
                    }
                    None => failed.push(json!({"id": id.0, "error": format!("{out}: written but could not be imported")})),
                }
            }
            Err(e) => failed.push(json!({"id": id.0, "error": e})),
        }
    }
    drop(task);
    Ok(json!({"copies": copies, "failed": failed, "cancelled": cancelled}))
}

pub fn edit_specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.flatField",
                "Flat-Field Correction…",
                ["Library"],
                None,
                "{reference?: id (default: the active photo), ids?: the photos to correct (default: the selection without the reference)}: fit a smooth per-colour gain map from the reference (a raw shot through a diffuser with the same lens and aperture) and write each target as `<name>-FlatField.dng` next to it with that GainMap in OpcodeList2, imported and stacked on its original; refuses targets of another sensor size or CFA layout; shows a cancellable activity row → {copies: [{path, id, original}], failed: [{id, error}], cancelled}",
                has_selection,
                flat_field
            )
        },
        cmd!(
            "photo.duplicate",
            "Duplicate",
            ["Photo", "File"],
            None,
            "{ids?}: copy each photo's file next to it (`-copy`) and add it with the same settings, metadata and albums (a real file, unlike a virtual copy) → {ids}",
            has_selection,
            duplicate
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.reload",
                "Reload from Disk",
                ["Photo", "File"],
                None,
                "{ids?}: re-read photos whose files changed on disk (e.g. saved by an external editor), or raws shown from their embedded preview that can be decoded now; camera fields the catalog lacks are filled in, and so is the lens data the file carries (an untouched photo then gets its lens correction turned on as import would; an edited one keeps its settings); in the app the files are read in the background (activity row `reload`, cancellable) and the reply is {background: true, count} unless `wait: true` → {reloaded, failed: [{id, error}] (files that couldn't be read, left unchanged)}",
                has_selection,
                reload
            )
        },
        cmd!(
            "photo.editExternal",
            "Edit Copy for External Editor",
            [],
            None,
            "{ids?, colorSpace?: adobeRgb (default) | proPhoto | displayP3 | srgb, format?: tiff (default) | psd, bitDepth?: 16 (default) | 8, dir?}: render each selected photo (or `ids`, at most 50) with its edits as `<name>-Edit.tif` (or `.psd`, flat, which PhotoCraft saves back to in place) next to it, add each stacked on its original and select the copies → {path, id, original (the first copy), copies: [{path, id, original, warnings?}], warnings?: [text] (what a render left out without failing)} (the app then opens them in the external editor)",
            has_active,
            edit_external
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.renderToDng",
                "Render to DNG",
                ["Photo", "File"],
                None,
                "{ids?, colorSpace?: proPhoto (default) | rec2020 | adobeRgb | displayP3 | srgb, dir?}: render each selected photo (or `ids`, at most 500) with its edits as a linear 16-bit float DNG `<name>-Rendered.dng` next to it (a demo photo into `dir`), add each stacked on its original and select them; a batch shows in the activity stack and can be cancelled between photos → {copies: [{path, id, original}], failed: [{id, error}], warnings?: [text] (what a render left out without failing; no key when there is none), cancelled}",
                has_selection,
                render_to_dng
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.updateDngPreview",
                "Update DNG Preview & Metadata",
                ["Metadata"],
                None,
                "{ids?, longEdge?: 256..4096 (1024), quality?: 1..100 (85)}: for each selected DNG (or `ids`, at most 500) rewrite the file atomically with a JPEG preview of the current edit (an sRGB preview IFD in SubIFDs; a preview of this app's from before is replaced) and the photo's current XMP embedded (merged into the packet already there); the raw data stays byte for byte. Refused with the reason, file untouched: DNGs written by Adobe software, unreadable or unfamiliar structures, an embedded XMP that cannot be read; non-DNG photos are skipped. Shows in the activity stack (cancel between photos) → {updated: [{id, path, bytes, preview: [w, h], replacedPreviews}], skipped: [{id, name, reason}], failed: [{id, name, error}], cancelled}",
                has_dng_selection,
                update_dng_preview
            )
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_catalog::{Photo, PhotoId, Source};

    #[test]
    fn reload_fills_what_is_missing_and_keeps_what_is_set() {
        // reload replaces a file date guess but not a stated time
        // Reload replaces the file-date guess with the capture time the file states now, and keeps a stated one.
        {
            let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.jpg".into() }, "x.jpg", "jpeg", 40, 30, "2026-10-06T00:00:00");
            ph.captured = Some("2026-01-01T10:00:00".into());
            ph.captured_fallback = ph.captured.clone();
            let mut info = crate::media::ProbeInfo { captured: Some("2025-05-05T08:30:00".into()), ..Default::default() };
            let ops = fill_missing_meta(PhotoId(1), &ph, &info);
            assert!(matches!(ops.as_slice(), [Op::SetCaptured { captured: Some(c), .. }] if c == "2025-05-05T08:30:00"), "{ops:?}");
            // a time that was stated (or edited by hand) stays
            ph.captured_fallback = None;
            assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty());
            // no stated time in the file now: the guess stays
            ph.captured_fallback = ph.captured.clone();
            info.captured = None;
            assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty());
        }
        // reload backfills camera parts and rederives label
        // A catalog from before Make and Model were kept separately gets its parts backfilled and its
        // label re-derived ("Canon Canon IXUS 185" → "Canon IXUS 185") on reload (upstream #1618).
        {
            let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.jpg".into() }, "x.jpg", "jpeg", 4000, 3000, "2026-10-06T00:00:00");
            ph.meta.camera = "Canon Canon IXUS 185".into();
            let mut info = crate::media::ProbeInfo::default();
            info.meta.camera = "Canon IXUS 185".into();
            info.meta.camera_make = "Canon".into();
            info.meta.camera_model = "Canon IXUS 185".into();
            let ops = fill_missing_meta(PhotoId(1), &ph, &info);
            let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
            assert_eq!((meta.camera_make.as_str(), meta.camera_model.as_str(), meta.camera.as_str()), ("Canon", "Canon IXUS 185", "Canon IXUS 185"));
            // nothing left missing: nothing to do
            ph.meta = (**meta).clone();
            assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty());
        }
        // reload fills only missing camera fields
        // Reload fills camera fields a photo lacks (a CR3 imported before CR3 metadata was read) and keeps
        // everything already set.
        {
            let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.cr3".into() }, "x.cr3", "CR3", 1620, 1080, "2026-10-06T00:00:00");
            ph.content_hash = Some("read".into());
            ph.meta.title = "Mine".into();
            ph.meta.iso = Some(800);
            let mut info = crate::media::ProbeInfo { captured: Some("2026-10-04T08:16:11".into()), ..Default::default() };
            info.meta.camera = "Canon EOS R6 Mark III".into();
            info.meta.lens = "RF24-105mm".into();
            info.meta.iso = Some(400);
            info.meta.aperture = Some(6.3);
            let ops = fill_missing_meta(PhotoId(1), &ph, &info);
            let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
            assert_eq!((meta.camera.as_str(), meta.lens.as_str(), meta.aperture), ("Canon EOS R6 Mark III", "RF24-105mm", Some(6.3)));
            assert_eq!((meta.title.as_str(), meta.iso), ("Mine", Some(800)), "set fields are kept");
            assert!(matches!(ops.get(1), Some(Op::SetCaptured { captured: Some(_), .. })));
            // nothing missing → nothing to do
            ph.meta = (**meta).clone();
            ph.captured = Some("2026-10-04T08:16:11".into());
            assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty());
        }
        // reload fills a missing focus point
        // Reload from Disk gives a photo imported before focus points were read its camera focus point,
        // and never replaces one it has.
        {
            let fp = |x: f64| lcc_meta::FocusPoint {
                rect: lcc_meta::Rect { x0: x, y0: 0.4, x1: x + 0.02, y1: 0.42 },
                mode: Some("AF-C".into()),
                area: None,
                tracking: None,
            };
            let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.arw".into() }, "x.arw", "ARW", 8640, 5760, "2026-10-06T00:00:00");
            ph.captured = Some("2026-10-04T08:16:11".into());
            let mut info = crate::media::ProbeInfo { captured: ph.captured.clone(), ..Default::default() };
            info.meta.focus = Some(fp(0.3));
            let ops = fill_missing_meta(PhotoId(1), &ph, &info);
            let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
            assert_eq!(meta.focus, Some(fp(0.3)));
            ph.meta.focus = Some(fp(0.1));
            assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty(), "a known focus point is kept");
        }
        // Reload from Disk gives a photo imported earlier the maker note's values and, over the range it was named by,
        // the lens's name; a lens named any other way is kept.
        {
            let range = "70.0-300.0 mm f/4.5-6.3";
            let name = "AF-P DX Nikkor 70-300mm f/4.5-6.3G ED VR";
            let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.nef".into() }, "x.nef", "NEF", 8, 6, "2026-10-06T00:00:00");
            ph.captured = Some("2026-10-04T08:16:11".into());
            let mut info = crate::media::ProbeInfo { captured: ph.captured.clone(), ..Default::default() };
            info.meta.lens = name.into();
            info.meta.maker_lens = Some(lcc_catalog::MakerLens { name: name.into(), profile_name: range.into() });
            info.meta.maker_serial = "2000123".into();
            info.meta.image_number = Some(4321);
            info.meta.mechanical_shutter_count = Some(1234);
            info.meta.camera_notes = Some(Box::new(lcc_meta::CameraNotes { burst_group: Some(7), ..Default::default() }));
            for had in [range, ""] {
                ph.meta.lens = had.into();
                let ops = fill_missing_meta(PhotoId(1), &ph, &info);
                let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
                assert_eq!(
                    (meta.lens.as_str(), meta.serial(), meta.image_number, meta.mechanical_shutter_count),
                    (name, "2000123", Some(4321), Some(1234))
                );
                assert_eq!((meta.profile_lens(), meta.camera_serial.as_str()), (range, ""), "profiles and bodies go as before");
                assert_eq!(meta.camera_notes, info.meta.camera_notes);
            }
            ph.meta = info.meta.clone();
            ph.meta.lens = "My lens".into();
            ph.meta.image_number = Some(1);
            assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty());
            assert_eq!(ph.meta.profile_lens(), "My lens");
        }
    }

    fn lens() -> lcc_develop::EmbeddedLens {
        lcc_develop::EmbeddedLens {
            warp: Some(lcc_develop::EmbeddedWarp { planes: [[1.0, -0.1, 0.03, 0.0, 0.0, 0.0]; 3], ..Default::default() }),
            vignette: None,
            stages: Default::default(),
            on_by_default: false,
        }
    }
    /// A Nikon Z's correction is turned on by import alone: a photo already in the library keeps its setting and its
    /// default through Reload, edited or not, while a catalog import's stand-in passes its default on to the file's data.
    #[test]
    fn reload_never_turns_on_a_cameras_own_correction_and_keeps_the_records_default() {
        let nef =
            || lcc_catalog::Photo::new(lcc_catalog::PhotoId(1), Source::File { path: "/x.nef".into() }, "x.nef", "NEF", 8, 6, "2026-10-06T00:00:00");
        let own = lcc_develop::EmbeddedLens { on_by_default: true, ..lens() };
        let info = crate::media::ProbeInfo { embedded_lens: Some(own), ..Default::default() };
        let apply = |ph: lcc_catalog::Photo, info: &crate::media::ProbeInfo| {
            let ops = lens_ops(ph.id, &ph, info);
            let mut c = lcc_catalog::Catalog::default();
            c.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();
            for op in ops {
                c.apply(op).unwrap();
            }
            let after = (**c.photo(lcc_catalog::PhotoId(1)).unwrap()).clone();
            assert!(lens_ops(after.id, &after, info).is_empty(), "nothing more to do the second time");
            after
        };
        let old = apply(nef(), &info);
        assert!(!old.develop.optics.lens_profile && !old.is_edited());
        assert!(old.embedded_lens.as_deref().is_some_and(|l| !l.on_by_default && l.warp.is_some()));
        // imported before its file was read, whatever its edits: the default stays on, and the switch as it is
        for on in [true, false] {
            let mut pending = nef();
            pending.embedded_lens = Some(Box::new(crate::files::unread_camera_lens()));
            let d = std::sync::Arc::make_mut(&mut pending.develop);
            (d.optics.lens_profile, d.light.exposure) = (on, 0.7);
            let own = crate::media::ProbeInfo {
                embedded_lens: Some(lcc_develop::EmbeddedLens { on_by_default: true, ..lens() }),
                lens_from_file: true,
                ..Default::default()
            };
            let after = apply(pending.clone(), &own);
            assert_eq!(after.develop.optics.lens_profile, on);
            assert!(after.embedded_lens.as_deref().is_some_and(|l| l.on_by_default && l.warp.is_some()));
            // a file that still can't be decoded leaves the stand-in
            let unreadable = crate::media::ProbeInfo { preview_only: Some("not decodable yet".into()), ..Default::default() };
            assert!(lens_ops(pending.id, &pending, &unreadable).is_empty());
        }
        // a format's own correction still turns on for an untouched record, but not over a default-preset look
        let plain = crate::media::ProbeInfo { embedded_lens: Some(lens()), ..Default::default() };
        let mut looked = old_rw2();
        looked.import_look = Some(looked.develop.clone());
        assert!(!apply(looked, &plain).develop.optics.lens_profile);
        assert!(apply(old_rw2(), &plain).develop.optics.lens_profile);
    }

    /// A catalog import's stand-in: box on everywhere, as import leaves it before the file is read.
    fn stand_in() -> lcc_catalog::Photo {
        let mut p = lcc_catalog::Photo::new(
            lcc_catalog::PhotoId(1),
            Source::File { path: "/x.nef".into() },
            "x.nef",
            "NEF",
            6048,
            4032,
            "2026-10-06T00:00:00",
        );
        p.kind = lcc_catalog::MediaKind::Raw;
        p.embedded_lens = Some(Box::new(crate::files::unread_camera_lens()));
        p.develop = std::sync::Arc::new(p.camera_defaults());
        assert!(p.develop.optics.lens_profile);
        p.history = vec![lcc_catalog::HistoryStep { label: "Exposure".into(), settings: p.develop.clone(), batch: None }];
        p.versions = vec![lcc_catalog::Version { name: "v".into(), created: "2026-10-06T00:00:00".into(), settings: p.develop.clone(), auto: false }];
        p.before = Some(p.develop.clone());
        p
    }

    fn after_read(ph: lcc_catalog::Photo, info: &crate::media::ProbeInfo) -> lcc_catalog::Photo {
        let ops = lens_ops(ph.id, &ph, info);
        let mut c = lcc_catalog::Catalog::new();
        c.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();
        for op in ops {
            c.apply(op).unwrap();
        }
        (**c.photo(lcc_catalog::PhotoId(1)).unwrap()).clone()
    }

    /// The box in the current settings, History, Versions and the Before view.
    fn boxes(p: &lcc_catalog::Photo) -> [bool; 4] {
        [
            p.develop.optics.lens_profile,
            p.history[0].settings.optics.lens_profile,
            p.versions[0].settings.optics.lens_profile,
            p.before.as_ref().unwrap().optics.lens_profile,
        ]
    }

    /// Once the file is read, a stand-in stays on only for a camera's own correction that starts on. Anything else (no
    /// lens data, a lens database match, a cropped image area) takes the switch back everywhere it put it.
    #[test]
    fn a_stand_in_the_file_does_not_bear_out_is_taken_back() {
        let info = |embedded_lens, lens_from_file| crate::media::ProbeInfo { embedded_lens, lens_from_file, ..Default::default() };
        for (what, read) in
            [("no correction", info(None, false)), ("database match", info(Some(lens()), false)), ("cropped area", info(Some(lens()), true))]
        {
            let after = after_read(stand_in(), &read);
            assert_eq!(boxes(&after), [false; 4], "{what}");
            assert_eq!(after.embedded_lens.as_deref().map(|l| l.on_by_default), read.embedded_lens.map(|_| false), "{what}");
            assert!(!after.is_edited(), "{what}");
            assert!(lens_ops(after.id, &after, &read).is_empty(), "{what}: nothing more to do");
        }
        // a lens the user picked says nothing about the file: the stand-in's default and switch stay
        let mut picked = stand_in();
        std::sync::Arc::make_mut(&mut picked.develop).optics.lens = Some(Default::default());
        for read in [info(None, false), info(Some(lens()), false)] {
            let after = after_read(picked.clone(), &read);
            assert_eq!(boxes(&after), [true; 4]);
            assert!(after.embedded_lens.as_deref().is_some_and(|l| l.on_by_default), "a missing pick doesn't lose the default");
        }
    }

    /// A read camera correction keeps its default while a picked lens the database lacks takes the record's place.
    #[test]
    fn a_missing_picked_lens_keeps_the_photos_default() {
        let mut p = stand_in();
        p.embedded_lens = Some(Box::new(lcc_develop::EmbeddedLens { on_by_default: true, ..lens() }));
        std::sync::Arc::make_mut(&mut p.develop).optics.lens = Some(Default::default());
        let gone = after_read(p.clone(), &crate::media::ProbeInfo::default());
        assert_eq!(gone.embedded_lens.as_deref(), Some(&crate::files::unread_camera_lens()));
        // without a pick, a file with no correction drops the record
        std::sync::Arc::make_mut(&mut p.develop).optics.lens = None;
        assert_eq!(after_read(p, &crate::media::ProbeInfo::default()).embedded_lens, None);
    }

    fn old_rw2() -> lcc_catalog::Photo {
        // as an older build catalogued it: no lens data, correction off
        lcc_catalog::Photo::new(lcc_catalog::PhotoId(1), Source::File { path: "/x.rw2".into() }, "x.rw2", "RW2", 4592, 3448, "2026-10-06T00:00:00")
    }

    #[test]
    fn reload_adds_lens_data_and_respects_the_users_settings() {
        // reload adds lens data and turns the correction on for an untouched photo
        {
            let ph = old_rw2();
            let info = crate::media::ProbeInfo { embedded_lens: Some(lens()), ..Default::default() };
            let ops = lens_ops(ph.id, &ph, &info);
            assert!(matches!(ops.first(), Some(Op::SetEmbeddedLens { lens: Some(_), .. })), "{ops:?}");
            let Some(Op::SetDevelop { settings, .. }) = ops.get(1) else { panic!("{ops:?}") };
            assert!(settings.optics.lens_profile);
            // once applied, the photo is still "unedited" and has what import would have given it
            let mut c = lcc_catalog::Catalog::default();
            c.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();
            for op in ops {
                c.apply(op).unwrap();
            }
            let after = c.photo(lcc_catalog::PhotoId(1)).unwrap();
            assert_eq!(after.embedded_lens.as_deref().copied(), Some(lens()));
            assert!(!after.is_edited());
            assert_eq!(*after.develop, after.camera_defaults());
            assert!(lens_ops(after.id, after, &info).is_empty(), "nothing more to do the second time");
        }
        // reload adds lens data but keeps an edited photos settings
        {
            let mut ph = old_rw2();
            let mut d = (*ph.develop).clone();
            d.light.exposure = 0.7;
            ph.develop = std::sync::Arc::new(d);
            assert!(ph.is_edited());
            let info = crate::media::ProbeInfo { embedded_lens: Some(lens()), ..Default::default() };
            let ops = lens_ops(ph.id, &ph, &info);
            assert!(matches!(ops.as_slice(), [Op::SetEmbeddedLens { lens: Some(_), .. }]), "{ops:?}");
        }
        // reload leaves a photo whose user switched the correction off alone
        {
            let mut ph = old_rw2();
            ph.embedded_lens = Some(Box::new(lens()));
            let mut d = ph.camera_defaults();
            d.optics.lens_profile = false;
            ph.develop = std::sync::Arc::new(d);
            let info = crate::media::ProbeInfo { embedded_lens: Some(lens()), ..Default::default() };
            assert!(lens_ops(ph.id, &ph, &info).is_empty());
        }
    }

    /// End to end on a public Panasonic raw (skipped without the corpus): a catalog from before the lens data was read
    /// gets it on Reload, the render changes to the corrected one, and Undo takes it all back.
    #[test]
    fn corpus_reload_corrects_an_rw2_catalogued_without_lens_data() {
        let root =
            lcc_brand::env_os("CORPUS").map(std::path::PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"));
        let f = root.join("raw/rw2-panasonic-gx80.rw2");
        if !f.exists() {
            lcc_testkit::skip!(Corpus, "{} absent", f.display());
            return;
        }
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [f.to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        let ph = s.catalog.photo(id).unwrap().clone();
        assert!(ph.embedded_lens.is_some() && ph.develop.optics.lens_profile, "import reads it");
        // back to how 0.4.0 catalogued it
        let mut old = (*ph.develop).clone();
        old.optics.lens_profile = false;
        s.catalog.apply(Op::SetEmbeddedLens { id, lens: None }).unwrap();
        s.catalog.apply(Op::SetDevelop { id, settings: std::sync::Arc::new(old), label: "x".into(), edited: None }).unwrap();
        s.media.forget(id);
        // (no render before the Reload: since upstream #3781 a decode records the file's lens in the catalog itself,
        // which would leave Reload nothing to read; the uncorrected render is taken after the Undo instead)
        let r = s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(r["reloaded"], json!([id.0]));
        let now = s.catalog.photo(id).unwrap().clone();
        assert_eq!(now.embedded_lens, ph.embedded_lens);
        assert!(now.develop.optics.lens_profile && !now.is_edited());
        let corrected = s.render_now(id, 160, 120).unwrap().image.data;
        s.execute("edit.undo", &json!({})).unwrap();
        let undone = s.catalog.photo(id).unwrap();
        assert!(undone.embedded_lens.is_none() && !undone.develop.optics.lens_profile, "one undo step");
        s.media.forget(id);
        assert_ne!(s.render_now(id, 160, 120).unwrap().image.data, corrected, "the corrected render differs");
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lc-render-dng-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn flat_field_writes_stacked_corrected_dngs_and_refuses_other_sensors() {
        let dir = scratch("flatfield");
        let mosaic = |w: usize, h: usize, level: f64| -> Vec<u16> {
            (0..w * h)
                .map(|i| {
                    let (dx, dy) = ((i % w) as f64 / w as f64 - 0.5, (i / w) as f64 / h as f64 - 0.5);
                    (256.0 + level * (1.0 - (dx * dx + dy * dy)) * 15000.0) as u16
                })
                .collect()
        };
        let write = |name: &str, w: usize, h: usize, level: f64| {
            let p = dir.join(name);
            std::fs::write(&p, crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", mosaic(w, h, level), None, Default::default())).unwrap();
            p.to_string_lossy().to_string()
        };
        let (flat, target, small) = (write("flat.dng", 128, 96, 0.7), write("t.dng", 128, 96, 0.3), write("small.dng", 64, 48, 0.3));
        let mut s = Session::new();
        let r = s.execute("library.import", &json!({"paths": [flat, target, small]})).unwrap();
        let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
        assert_eq!(ids.len(), 3, "{r}");
        let r = s.execute("photo.flatField", &json!({"reference": ids[0], "ids": ids})).unwrap();
        assert_eq!(r["cancelled"], false);
        let copies = r["copies"].as_array().unwrap();
        assert_eq!(copies.len(), 1, "{r}");
        assert_eq!(r["failed"][0]["id"].as_u64(), Some(ids[2]), "the other sensor size is refused: {r}");
        let path = copies[0]["path"].as_str().unwrap();
        assert!(path.ends_with("t-FlatField.dng"), "{path}");
        let n = lcc_raw::decode(&std::fs::read(path).unwrap()).unwrap().normalized().unwrap();
        let (lo, hi) = n.data.iter().fold((f32::MAX, f32::MIN), |(a, b), &v| (a.min(v), b.max(v)));
        assert!((hi - lo) / hi < 0.08, "flattened: {lo}..{hi}");
        let new = PhotoId(copies[0]["id"].as_u64().unwrap());
        assert!(s.catalog.stack_of(new).unwrap().photos.contains(&PhotoId(ids[1])), "stacked on its original");
        assert!(s.activity.list().is_empty());
        assert!(s.execute("photo.flatField", &json!({"reference": ids[0], "ids": [ids[0]]})).is_err(), "no targets");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One test for the plain run (each photo is rendered at full size, so the renders are the cost): explicit ids
    /// work without a selection, the copy is a linear DNG stacked on its original and selected, a second run never
    /// overwrites, and a photo edited in HDR renders too.
    #[test]
    fn render_to_dng_adds_stacked_linear_dngs() {
        let dir = scratch("stack");
        let mut s = Session::with_demo();
        let orig = s.visible()[0];
        // explicit ids need no selection
        s.execute("library.select", &json!({"ids": []})).unwrap();
        assert!(s.selection.ids.is_empty(), "selection was cleared");
        let r = s.execute("photo.renderToDng", &json!({"ids": [orig.0], "dir": dir.to_string_lossy()})).unwrap();
        assert_eq!(r["cancelled"], false);
        let copies = r["copies"].as_array().unwrap();
        assert_eq!(copies.len(), 1, "the explicit target was rendered: {r}");
        let c = &copies[0];
        let path = c["path"].as_str().unwrap();
        assert!(path.ends_with("-Rendered.dng"), "{path}");
        let raw = lcc_raw::decode(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!((raw.cpp, raw.cfa.is_none()), (3, true));
        let new = PhotoId(c["id"].as_u64().unwrap());
        assert_eq!(c["original"].as_u64(), Some(orig.0));
        let st = s.catalog.stack_of(new).unwrap();
        assert_eq!((st.photos.first(), st.photos.contains(&orig)), (Some(&new), true), "stacked on top of its original");
        assert_eq!(s.selection.ids, vec![new], "the new DNG is selected");
        assert!(s.activity.list().is_empty(), "the activity row ends with the command");
        // a second run never overwrites, and HDR editing on the photo is no obstacle
        s.execute("develop.hdr", &json!({"id": orig.0, "enabled": true})).unwrap();
        let again = s.execute("photo.renderToDng", &json!({"ids": [orig.0], "dir": dir.to_string_lossy()})).unwrap();
        let second = again["copies"][0]["path"].as_str().unwrap();
        assert_ne!(second, path);
        assert!(std::path::Path::new(second).exists() && std::path::Path::new(path).exists(), "both DNGs are on disk");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Render to DNG writes a new file only: one that appears at the name after the export looked is kept, and the DNG
    /// takes the next name. What the render reports is part of the command's result.
    #[test]
    fn render_to_dng_keeps_a_file_that_appears_and_reports_warnings() {
        use std::io::Write as _;
        fn rival_then_write(path: &str, bytes: &[u8]) -> std::result::Result<bool, String> {
            if !path.contains("-Rendered-") && !std::path::Path::new(path).exists() {
                std::fs::write(path, b"theirs").map_err(|e| e.to_string())?;
            }
            crate::export::write_file_new_durable(path, bytes)
        }
        let dir = scratch("rival");
        let png = dir.join("shot.png");
        let img = lcc_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8, (y * 7) as u8, 90, 255]);
        std::fs::write(&png, crate::export::encode_image(&img, &crate::export::ExportOptions::default()).unwrap()).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [png.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        let job = crate::render_dng::prepare(&mut s, &json!({"ids": [id.0]})).unwrap();
        let (done, _) = job.run(crate::render_dng::DngWriter::with(rival_then_write), &mut |_| true);
        let path = done[0].result.clone().unwrap();
        assert!(path.ends_with("shot-Rendered-2.dng"), "{path}");
        assert_eq!(std::fs::read(dir.join("shot-Rendered.dng")).unwrap(), b"theirs");
        // a file name so long that the DNG's has to be cut: said in the result
        let long = dir.join(format!("{}.png", "n".repeat(240)));
        std::fs::copy(&png, &long).unwrap();
        std::fs::OpenOptions::new().append(true).open(&long).unwrap().write_all(b"x").unwrap();
        s.execute("library.import", &json!({"paths": [long.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().find(|p| p.file_name.starts_with("nnn")).unwrap().id;
        let r = s.execute("photo.renderToDng", &json!({"ids": [id.0]})).unwrap();
        assert!(r["warnings"].to_string().contains("cut"), "{r}");
        // a render with nothing left out has no `warnings` key (one shape for every export result: `export_warnings`)
        let other = dir.join("other.png");
        let img = lcc_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 3) as u8, (y * 11) as u8, 20, 255]);
        std::fs::write(&other, crate::export::encode_image(&img, &crate::export::ExportOptions::default()).unwrap()).unwrap();
        s.execute("library.import", &json!({"paths": [other.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().find(|p| p.file_name == "other.png").unwrap().id;
        let clean = s.execute("photo.renderToDng", &json!({"ids": [id.0]})).unwrap();
        assert!(clean.get("warnings").is_none(), "{clean}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The command itself writes a DNG as a new file: a name that the look finds free but is taken (a link to nowhere,
    /// which `exists` can't see and the write can) is left alone, and the DNG takes the next name. This goes through the
    /// command's own writer, which the test above (a writer handed to the job) does not.
    #[cfg(unix)]
    #[test]
    fn the_render_to_dng_command_never_replaces_what_is_at_the_name() {
        let dir = scratch("rival-command");
        let png = dir.join("pier.png");
        let img = lcc_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8, (y * 7) as u8, 90, 255]);
        std::fs::write(&png, crate::export::encode_image(&img, &crate::export::ExportOptions::default()).unwrap()).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [png.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        let taken = dir.join("pier-Rendered.dng");
        let elsewhere = dir.join("elsewhere.dng");
        std::os::unix::fs::symlink(&elsewhere, &taken).unwrap();
        let r = s.execute("photo.renderToDng", &json!({"ids": [id.0]})).unwrap();
        let path = r["copies"][0]["path"].as_str().unwrap();
        assert!(path.ends_with("pier-Rendered-2.dng"), "{r}");
        assert!(std::fs::symlink_metadata(&taken).unwrap().file_type().is_symlink() && !elsewhere.exists(), "the link is as it was");
        assert!(std::fs::metadata(path).is_ok_and(|m| m.len() > 100), "the DNG is at the next name");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_to_dng_rejects_bad_params_and_cancels_between_photos() {
        let mut s = Session::with_demo();
        let id = s.visible()[0];
        assert!(s.execute("photo.renderToDng", &json!({"ids": [id.0]})).is_err(), "a demo photo needs `dir`");
        assert!(s.execute("photo.renderToDng", &json!({"ids": [id.0], "dir": "/x", "colorSpace": "cmyk"})).is_err());
        let dir = scratch("cancel");
        let ids: Vec<u64> = s.visible().iter().take(6).map(|i| i.0).collect();
        let activity = s.activity.clone();
        let stop = std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            while t0.elapsed().as_secs() < 30 {
                if let Some(t) = activity.list().into_iter().find(|t| t.kind == "renderDng" && t.cancellable) {
                    activity.cancel(t.id).unwrap();
                    return true;
                }
                std::thread::yield_now();
            }
            false
        });
        let r = s.execute("photo.renderToDng", &json!({"ids": ids, "dir": dir.to_string_lossy()})).unwrap();
        assert!(stop.join().unwrap(), "the batch showed a cancellable activity row");
        assert_eq!(r["cancelled"], true, "{r}");
        assert!(r["copies"].as_array().unwrap().len() < 6);
        assert!(s.activity.list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reload from Disk repairs a shutter speed an older import rounded (0.4 s stored as `1/2`, with no exact
    /// time): the photo takes the file's exact time and today's text. A shutter speed set by hand that is not what
    /// an import wrote, and one that already has its exact time, are kept (upstream #1692).
    #[test]
    fn reload_repairs_a_shutter_speed_an_older_import_rounded() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.nef".into() }, "x.nef", "NEF", 6000, 4000, "2026-10-06T00:00:00");
        ph.content_hash = Some("read".into());
        ph.captured = Some("2026-10-04T08:16:11".into());
        let mut info = crate::media::ProbeInfo { captured: ph.captured.clone(), ..Default::default() };
        for (t, legacy, shown) in [
            (0.4, "1/2", "0.4"),
            (2.5, "2", "2.5\u{2033}"),
            (1.0 / 2.8, "1/3", "0.3571"),
            (1.0 / 2.8, "0.4", "0.3571"),
            (1.0 / 250.0, "1/250", "1/250"),
        ] {
            info.meta.exposure_time = Some(t);
            info.meta.shutter = lcc_meta::exposure_display_of(t).unwrap();
            ph.meta.shutter = legacy.into();
            ph.meta.exposure_time = None;
            let ops = fill_missing_meta(PhotoId(1), &ph, &info);
            let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{t}: {ops:?}") };
            assert_eq!((meta.shutter.as_str(), meta.exposure_time), (shown, Some(t)), "{t}");
            assert_eq!(meta.shutter_seconds(), Some(t), "{t}");
            // repaired → nothing more to do
            ph.meta = (**meta).clone();
            assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty(), "{t}");
        }
        // typed by hand, not what any import wrote for this file
        info.meta.exposure_time = Some(0.4);
        info.meta.shutter = "0.4".into();
        ph.meta.shutter = "1/8".into();
        ph.meta.exposure_time = None;
        assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty(), "a hand-set shutter speed is kept");
        // already has an exact time (the text was edited afterwards): kept
        ph.meta.shutter = "1/2".into();
        ph.meta.exposure_time = Some(0.4);
        assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty(), "a photo with an exact time is left alone");
    }

    /// The first read of an original: its exact exposure time and ISO replace what a catalog gave the photo and its copy, and
    /// the maker note's name the range the lens was named by. What the file doesn't state stays, and so does what is set by
    /// the time of a later read.
    #[test]
    fn the_first_read_of_an_original_puts_a_catalogs_rounded_exposure_right() {
        let range = "400.0 mm f/2.8";
        let mut cat = lcc_catalog::Catalog::new();
        let mut photo = Photo::new(PhotoId(1), Source::File { path: "/x.nef".into() }, "x.nef", "NEF", 6000, 4000, "");
        photo.meta.shutter = "1/13".into();
        photo.meta.exposure_time = Some(1.0 / 13.0);
        photo.meta.iso = Some(80);
        photo.meta.aperture = Some(2.8);
        photo.meta.lens = range.into();
        cat.apply(Op::AddPhoto { photo: Box::new(photo.clone()) }).unwrap();
        (photo.id, photo.copy_of) = (PhotoId(2), Some(PhotoId(1)));
        photo.meta.title = "My copy".into();
        cat.apply(Op::AddPhoto { photo: Box::new(photo.clone()) }).unwrap();
        let mut info = crate::media::ProbeInfo { width: 6000, height: 4000, ..Default::default() };
        info.content_hash = Some("read".into());
        info.meta.shutter = "1/14".into();
        info.meta.exposure_time = Some(1.0 / 14.0);
        info.meta.iso = Some(79);
        info.meta.lens = "AF-S Nikkor 400mm f/2.8D IF-ED II".into();
        info.meta.maker_lens = Some(lcc_catalog::MakerLens { name: info.meta.lens.clone(), profile_name: range.into() });
        let read = |cat: &mut lcc_catalog::Catalog, info: &crate::media::ProbeInfo| {
            let (mut ops, mut changed) = (Vec::new(), Vec::new());
            reload_ops(cat, PhotoId(1), info, Reach::Family, &mut ops, &mut changed, &mut Vec::new());
            for op in ops {
                cat.apply(op).unwrap();
            }
            changed.len()
        };
        let is = |cat: &lcc_catalog::Catalog, id: u64| {
            let m = cat.photo(PhotoId(id)).unwrap().meta.clone();
            (m.shutter, m.exposure_time, m.iso, m.aperture, m.lens, m.title)
        };
        let want = |title: &str| ("1/14".to_string(), Some(1.0 / 14.0), Some(79), Some(2.8), info.meta.lens.clone(), title.to_string());
        let mut nothing_stated = cat.clone();
        assert_eq!(read(&mut cat, &info), 2);
        assert_eq!((is(&cat, 1), is(&cat, 2)), (want(""), want("My copy")));
        // the file has other values by the next read (it was replaced, say): that fills gaps only
        let (first, exact) = (info.meta.clone(), (is(&cat, 1), is(&cat, 2)));
        (info.meta.shutter, info.meta.exposure_time, info.meta.iso) = ("1/2".into(), Some(0.5), Some(6400));
        assert_eq!(read(&mut cat, &info), 0);
        assert_eq!((is(&cat, 1), is(&cat, 2)), exact);
        // a file that states neither: what the catalog gave stays
        info.meta = lcc_catalog::Meta { shutter: String::new(), exposure_time: None, iso: None, maker_lens: None, ..first };
        read(&mut nothing_stated, &info);
        assert_eq!(is(&nothing_stated, 1), ("1/13".into(), Some(1.0 / 13.0), Some(80), Some(2.8), range.into(), String::new()));
    }

    #[test]
    fn reload_repairs_legacy_shutter_on_copies_without_replacing_edits() {
        let mut cat = lcc_catalog::Catalog::new();
        let mut source = Photo::new(PhotoId(1), Source::File { path: "/x.nef".into() }, "x.nef", "NEF", 6000, 4000, "");
        source.content_hash = Some("read".into());
        source.meta.shutter = "1/2".into();
        cat.apply(Op::AddPhoto { photo: Box::new(source.clone()) }).unwrap();
        for (id, text, exact) in [(2, "1/2", None), (3, "0.4", None), (4, "1/8", None), (5, "1/2", Some(0.4))] {
            let mut copy = source.clone();
            copy.id = PhotoId(id);
            copy.copy_of = Some(source.id);
            copy.meta.shutter = text.into();
            copy.meta.exposure_time = exact;
            copy.meta.title = "My copy".into();
            cat.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
        }
        let mut info = crate::media::ProbeInfo::default();
        info.meta.shutter = "0.4".into();
        info.meta.exposure_time = Some(0.4);
        info.meta.title = "File title".into();
        let (mut ops, mut changed, mut hashed) = (Vec::new(), Vec::new(), Vec::new());
        reload_ops(&cat, source.id, &info, Reach::Family, &mut ops, &mut changed, &mut hashed);
        for op in ops {
            cat.apply(op).unwrap();
        }
        for id in [1, 2, 3] {
            let m = &cat.photo(PhotoId(id)).unwrap().meta;
            assert_eq!((m.shutter.as_str(), m.exposure_time, m.shutter_seconds()), ("0.4", Some(0.4), Some(0.4)), "{id}");
        }
        for (id, text, exact) in [(4, "1/8", None), (5, "1/2", Some(0.4))] {
            let m = &cat.photo(PhotoId(id)).unwrap().meta;
            assert_eq!((m.shutter.as_str(), m.exposure_time), (text, exact), "{id}");
        }
        for id in [2, 3, 4, 5] {
            assert_eq!(cat.photo(PhotoId(id)).unwrap().meta.title, "My copy", "{id}");
        }
    }

    /// A job state for the thread, on a fake clock.
    fn job() -> std::sync::Arc<crate::io_sched::JobState> {
        let clock: std::sync::Arc<dyn crate::io_sched::clock::Clock> = std::sync::Arc::new(crate::io_sched::clock::FakeClock::default());
        let key = lcc_catalog::folders::volume_key("/a", &lcc_catalog::folders::Mounts::none());
        std::sync::Arc::new(crate::io_sched::JobState::new(1, key, clock, std::sync::Weak::new()))
    }

    /// Copy as DNG's write, as its job sees it: the DNG's bytes written and read back count as such
    /// (on the destination), and its temp file's flush runs as flushing, so the stall clock pauses
    /// for it as for a copy's flush (the computing span is open during the flush, closed after).
    #[test]
    fn a_dngs_write_counts_its_bytes_and_flushes_as_flushing() {
        use lcc_catalog::safe_file::WriteProgress;
        let job = job();
        let spans = crate::memory::with_job(Some(job.clone()), || {
            JobWrites.wrote(10);
            JobWrites.read_back(4);
            let mut during = None;
            JobWrites
                .flushing(&mut || {
                    during = Some(job.computing_for(job.now()).is_some());
                    Ok(())
                })
                .unwrap();
            (during, job.computing_for(job.now()).is_some())
        });
        assert_eq!(spans, (Some(true), false), "computing during the flush only");
        let m = job.moved();
        assert_eq!((m.read, m.written, m.read_back), (0, 10, 4));
        assert_eq!(job.on(), Some(Side::Dest));
    }

    /// The raw is read as a media file: a FIFO in its place (which `std::fs::read` would open and
    /// wait on for a writer forever) is refused at once, and nothing is written.
    #[cfg(unix)]
    #[test]
    fn a_fifo_in_place_of_the_raw_is_refused_without_waiting() {
        let dir = std::env::temp_dir().join(format!("lcc-dng-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("a.nef");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.to_string_lossy().to_string();
        std::thread::spawn(move || {
            let _ = tx.send(write_dng_with(None, &path, String::new()));
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("a FIFO must not be opened and waited on");
        assert!(got.as_ref().is_err_and(|e| e.contains("not a regular file")), "{got:?}");
        assert!(!dir.join("a.dng").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Convert / Copy as DNG writes the raw's own geometry as it is, so the gain table map of a raw that carries one (positioned
    /// on its active area) goes into the DNG with the rest of its look, and a raw without one gets none.
    #[test]
    fn a_converted_dng_keeps_the_gain_table_map() {
        let dir = crate::tests_xmp::temp_dir("convert-gain-map");
        let (with, map) = crate::tests_xmp::synthetic_dng_with_gain_table_map();
        let source = dir.join("a.nef");
        std::fs::write(&source, &with).unwrap();
        let out = write_dng_with(None, &source.to_string_lossy(), String::new()).unwrap();
        let back = lcc_raw::decode(&std::fs::read(&out).unwrap()).unwrap();
        assert_eq!(back.color.profile.gain_table_map.as_ref(), Some(&map), "the map is kept");
        let plain = dir.join("b.nef");
        std::fs::write(&plain, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        let out = write_dng_with(None, &plain.to_string_lossy(), String::new()).unwrap();
        assert!(lcc_raw::decode(&std::fs::read(&out).unwrap()).unwrap().color.profile.gain_table_map.is_none(), "no map in, none out");
    }

    /// Convert / Copy as DNG / the import's conversion / a plug-in's `convert.toDng` all write through [`write_dng_with`]: a raw
    /// whose opcode list was cut by the reader (past its cap of 4096 opcodes, or truncated) is refused with the message that
    /// says what is wrong and that the original is untouched, and nothing is written; the boundary is the first opcode not read
    /// (4095 and 4096 are converted, 4097 is not). The source is byte for byte what it was and the folder holds no other file.
    #[test]
    fn a_raw_whose_opcode_list_was_not_read_whole_is_not_converted() {
        let dir = crate::tests_xmp::temp_dir("convert-unread");
        let base = crate::tests_xmp::synthetic_dng_with(None, Default::default());
        for (what, ops, declared, unread) in [
            ("one below the cap", 4095, None, 0usize),
            ("exactly the cap", 4096, None, 0),
            ("one past the cap", 4097, None, 1),
            ("truncated", 3, Some(10u32), 7),
        ] {
            let sub = dir.join(what.replace(' ', "-"));
            std::fs::create_dir_all(&sub).unwrap();
            let source = sub.join("a.nef");
            let bytes = crate::tests_xmp::with_opcode_list3(&base, ops, declared);
            std::fs::write(&source, &bytes).unwrap();
            let path = source.to_string_lossy().to_string();
            let got = write_dng_with(None, &path, String::new());
            let mut names: Vec<String> = std::fs::read_dir(&sub).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
            names.sort();
            if unread == 0 {
                let out = got.unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!(names, ["a.dng", "a.nef"], "{what}");
                let back = lcc_raw::decode(&std::fs::read(&out).unwrap()).unwrap();
                assert_eq!((back.opcodes.list3.len(), back.opcodes.unread), (ops, 0), "{what}");
            } else {
                let e = got.expect_err(what);
                assert!(e.starts_with(&format!("{path}: ")), "{what}: names the file: {e}");
                assert!(e.contains(&format!("{unread} of its opcodes could not be read")), "{what}: {e}");
                assert!(e.contains("damaged or longer than") && e.contains("original file is untouched"), "{what}: {e}");
                assert_eq!(names, ["a.nef"], "{what}: nothing is left behind");
                assert_eq!(std::fs::read(&source).unwrap(), bytes, "{what}: the raw is untouched");
            }
        }
    }

    /// A 64 x 64 RGGB mosaic (12-bit, black 528) whose samples stop at `clip`: a sensor that saturates before its stated white.
    fn clipping_mosaic(clip: u16) -> lcc_raw::RawImage {
        let data = (0..64 * 64).map(|i| (528 + ((i % 64) * 60 + (i / 64) * 7) as u16 % 4000).min(clip)).collect();
        lcc_raw::RawImage {
            format: lcc_raw::RawFormat::Nef,
            width: 64,
            height: 64,
            cpp: 1,
            data: lcc_raw::RawData::U16(data),
            cfa: lcc_raw::Cfa::bayer("RGGB"),
            bits: 12,
            black: lcc_raw::BlackLevel::uniform(528.0),
            white: vec![4095.0],
            active_area: lcc_raw::Rect::new(0, 0, 64, 64),
            crop: lcc_raw::Rect::new(0, 0, 64, 64),
            orientation: lcc_raw::Orientation::Normal,
            color: Default::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: Default::default(),
            metadata: Default::default(),
            lens_metadata: Default::default(),
        }
    }

    /// `decode` of a DNG lifts a colour piled up below the stated white to the white, so the DNG written from a raw whose
    /// channels clip early does not decode to that raw: the conversion's own check must not call that a different raw. It
    /// compares the samples as stored, and still refuses data that is different, a wrong size or the wrong kind of sample.
    #[test]
    fn a_raw_with_an_early_clipping_channel_converts_and_a_different_one_does_not() {
        let raw = clipping_mosaic(3567);
        let dng = lcc_raw::write_dng(&raw, &lcc_raw::DngWriteOptions::default()).expect("writes");
        // fixture: the lift is what makes `decode` differ, so the old comparison refused this conversion
        let lifted = lcc_raw::decode(&dng).expect("decodes");
        assert_ne!(lifted.data, raw.data, "fixture: decode lifts the clipped samples to the white");
        assert!(check_written(&raw, &dng, "a.nef").is_ok(), "{:?}", check_written(&raw, &dng, "a.nef"));
        // data that is different is still refused: one sample changed after the write, a sample type, a size
        let mut other = raw.clone();
        if let lcc_raw::RawData::U16(d) = &mut other.data {
            d[100] = d[100].wrapping_add(1);
        }
        assert!(check_written(&other, &dng, "a.nef").is_err_and(|e| e.contains("doesn't hold the same raw data")));
        let floats = lcc_raw::RawImage { data: lcc_raw::RawData::F32(vec![0.5; 64 * 64]), ..raw.clone() };
        assert!(check_written(&floats, &dng, "a.nef").is_err());
        let taller = lcc_raw::RawImage { height: 32, data: lcc_raw::RawData::U16(vec![600; 64 * 32]), ..raw.clone() };
        assert!(check_written(&taller, &dng, "a.nef").is_err());
        // a raw that does not clip early passes as before, and a file that is no DNG says so
        let plain = clipping_mosaic(u16::MAX);
        assert!(check_written(&plain, &lcc_raw::write_dng(&plain, &lcc_raw::DngWriteOptions::default()).expect("writes"), "b.nef").is_ok());
        assert!(check_written(&raw, b"not a dng", "a.nef").is_err_and(|e| e.contains("doesn't decode")));
    }
}

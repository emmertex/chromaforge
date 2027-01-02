//! What a catalog says about one photo, as a library record: the one mapping that every import of a catalog uses.
//!
//! Two steps. [`start_photo`] makes the record the catalog's data goes onto: the photo the library has, a copy of its
//! master's record, or a new one made from the catalog alone. [`map_photo`] then puts the catalog's data on it. Neither
//! changes the library, allocates an id or looks a photo up: the importer does that, hands the records in, and turns the
//! result into ops.
//!
//! A Capture One variant goes the same way; what is only its own is in [`capture_one_settings`] and [`CaptureOneTally`].
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use lcc_catalog::imports::LabelColors;
use lcc_catalog::{Catalog, CopyrightStatus, Flag, MediaKind, Meta, Photo, PhotoId, Source};
use lcc_geom::Orientation;
use serde_json::Value;

use crate::import::{ImportWarning, NewPhotoLook};
use crate::lightroom_catalog::{
    CatalogPhoto, EXIF_CAMERA_MODEL, EXIF_CAMERA_SERIAL, apply_mapped, capture_one_curve_installed, fill_camera, history_steps,
    lightroom_orientation, mapped_settings, mapped_settings_from, never_touched, number, snapshot_versions, strip_unset_crs_fields,
    strip_xmp_sentinels, text, touch_time,
};

/// What the mapping reads besides the photo.
pub(crate) struct MapContext<'a> {
    /// For the names of the colour labels.
    pub catalog: &'a Catalog,
    /// What a photo made from the catalog alone starts with.
    pub look: NewPhotoLook<'a>,
    pub now: &'a str,
    /// Lightroom's values replace what the library has of its own (`updateExisting`).
    pub update_existing: bool,
    pub capture_one: bool,
    /// [`crate::lightroom_catalog::CatalogImport::develop_read`].
    pub develop_read: bool,
    /// The library is shared with another device, whose edits arrive without History.
    pub synced: bool,
    /// What the catalog's names of colour labels stand for, where the user said so.
    pub labels: Option<&'a LabelColors>,
}

/// What the catalog's data goes onto.
pub(crate) enum StartFrom<'a> {
    /// The photo is in the library. `added_now`: this import has just added it from its file, so it holds no edits of
    /// the library's own.
    Library { live: &'a Photo, added_now: bool },
    /// A virtual copy the library doesn't have: a new record from its master's.
    Master { id: PhotoId, master: &'a Photo },
    /// Another original with the same content is in the library, or was before the app wrote metadata into it: a new
    /// record from that photo's. `file`: the content hash and the size of this original, when the import read it.
    SameContent { id: PhotoId, twin: &'a Photo, file: Option<&'a (String, u64)> },
    /// Nothing but the catalog's own data: an original that is missing, or not read yet (issue #1303).
    Catalog { id: PhotoId },
}

/// The record the catalog's data goes onto, before any of it.
pub(crate) struct Started {
    pub photo: Photo,
    /// The library has the photo.
    existing: bool,
    /// The record holds no edits of the library's own.
    fresh: bool,
    /// The library's Copy Name stayed although the catalog has another.
    kept_name: bool,
}

/// What the import left out or changed of one photo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MapNote {
    /// The cached packet's own saved settings could not be read whole (the line says what was used).
    PacketSettings(String),
    PacketUnreadable(String),
    /// The catalog's capture time is not a date.
    CaptureTime(String),
    /// Nor is the one a new record would have had from its master or twin.
    InheritedCaptureTime(String),
    SettingsUnreadable(String),
    /// History steps that could not be read or applied.
    HistoryUnreadable(usize),
    /// The oldest History steps, past the limit.
    HistoryTrimmed(usize),
    SnapshotsUnreadable(usize),
    /// The library's own capture time is not a date, so the catalog's was not applied.
    LibraryCaptureTimeKept(String),
    /// The catalog's colour label is a name that stands for no label here.
    LabelNotImported(String),
}

impl MapNote {
    /// The line of the import's report for catalog image `image`. `source`: the program the catalog comes from.
    pub fn line(&self, image: i64, source: &str) -> String {
        match self {
            Self::PacketSettings(line) => line.clone(),
            Self::PacketUnreadable(e) => format!("image {image} XMP: {e}"),
            Self::CaptureTime(t) => format!("image {image}: capture time “{t}” is not a date; imported without it"),
            Self::InheritedCaptureTime(t) => format!("image {image}: inherited capture time “{t}” is not a date; imported without it"),
            Self::SettingsUnreadable(e) => format!("image {image} settings: {e}"),
            Self::HistoryUnreadable(n) => {
                format!("image {image}: {n} Lightroom history step(s) could not be read or applied; left out of History")
            }
            Self::HistoryTrimmed(n) => format!(
                "image {image}: History keeps the newest {} steps; the oldest {n} Lightroom step(s) were left out",
                lcc_catalog::HISTORY_LIMIT
            ),
            Self::SnapshotsUnreadable(n) => {
                format!("image {image}: {n} Lightroom snapshot(s) could not be read or applied; left out of Versions")
            }
            Self::LibraryCaptureTimeKept(t) => format!(
                "image {image}: the library's capture time “{t}” is not a date, so {source}'s was not applied (undoing the import could not restore it)"
            ),
            Self::LabelNotImported(name) => {
                format!("image {image}: {source}'s colour label “{name}” is not one of the label names here; not imported")
            }
        }
    }
}

/// One photo with the catalog's data on it.
pub(crate) struct Mapped {
    pub photo: Photo,
    /// The photo's develop settings, edit date, History and snapshots stay as the library has them.
    pub keep_develop: bool,
    /// The library kept something that the catalog has otherwise.
    pub kept: bool,
    /// The photo had been browsed only; it joins the library.
    pub was_local: bool,
    /// The catalog has no edit time for it that can be read.
    pub untimed: bool,
    pub history_steps: usize,
    pub snapshots: usize,
    /// Develop settings with no counterpart here.
    pub unmapped: Vec<String>,
    /// The typed form of [`MapNote::PacketSettings`].
    pub settings_warning: Option<ImportWarning>,
    pub notes: Vec<MapNote>,
}

/// What Capture One photos have in common that the report says once, with the number of photos.
#[derive(Default)]
pub(crate) struct CaptureOneTally {
    /// White balances applied on the relative scale (`crate::capture_one_develop`): approximate
    wb_approximate: usize,
    /// Exposures on rendered files above Capture One's highlight shoulder's start (`crate::capture_one_develop`): approximate
    exposure_approximate: usize,
    // Tone settings that are only approximate (`crate::capture_one_develop::approximate`): a negative Highlight, a
    // positive Shadow, a positive Saturation on a raw (as Vibrance), a negative Saturation on a rendered file
    highlight_approximate: usize,
    shadow_approximate: usize,
    saturation_as_vibrance: usize,
    saturation_rendered: usize,
    /// a positive Saturation on a rendered file, which isn't imported
    saturation_unimported: usize,
    /// Settings found not to apply only while putting them on the photo (the catalog's reader names the others), with
    /// the photos each was left off.
    apply_skipped: BTreeMap<String, usize>,
    /// Photos that may have edits of their own, which Update Existing did not take back to a default
    kept_edited_here: usize,
    /// Film curves whose base curve file isn't installed, by file stem, with the photos using each
    missing_curves: BTreeMap<String, usize>,
    /// (the curve folder is scanned again once per import, when a curve is missing but its file is in the folder)
    rescanned: bool,
    /// Photos with a film curve that weren't developed as raws (a file the app can't develop, or not read)
    not_raw: usize,
    /// Images that share their original with an earlier image of the import, and so its record
    pub shared_originals: usize,
}

impl CaptureOneTally {
    /// The lines of the import's report.
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        let Self {
            wb_approximate,
            exposure_approximate,
            highlight_approximate,
            shadow_approximate,
            saturation_as_vibrance,
            saturation_rendered,
            saturation_unimported,
            apply_skipped,
            kept_edited_here,
            missing_curves,
            rescanned: _,
            not_raw,
            shared_originals,
        } = self;
        if *exposure_approximate > 0 {
            warnings.push(format!(
                "Capture One Exposure: approximate on {exposure_approximate} photo(s); on a rendered file the exposure is converted, and above +{} EV Capture One's highlight shoulder isn't reproduced",
                crate::capture_one_develop::EXPOSURE_SHOULDER_EV
            ));
        }
        if *highlight_approximate > 0 {
            warnings.push(format!(
                "Capture One Highlight: approximate on {highlight_approximate} photo(s); strong negative values stay lighter than in Capture One in very bright areas"
            ));
        }
        if *shadow_approximate > 0 {
            warnings.push(format!(
                "Capture One Shadow: approximate on {shadow_approximate} photo(s); positive values are imported at twice their value, held to the app's 100, and strong lifts stay darker than in Capture One"
            ));
        }
        if *saturation_as_vibrance > 0 {
            warnings.push(format!(
                "Capture One Saturation: positive values on {saturation_as_vibrance} photo(s) are imported as Vibrance, which is approximate; skin tones stay less saturated than in Capture One, and strongly saturated colours are boosted a little less"
            ));
        }
        if *saturation_rendered > 0 {
            warnings.push(format!(
                "Capture One Saturation: approximate on {saturation_rendered} rendered file(s); negative values are imported one to one, and the most saturated colours don't darken as much as in Capture One"
            ));
        }
        if *saturation_unimported > 0 {
            warnings.push(format!(
                "Capture One Saturation (positive values): used on {saturation_unimported} rendered file(s), not imported yet (the photos keep the rest of their settings)"
            ));
        }
        if *wb_approximate > 0 {
            warnings.push(format!(
                "Capture One White Balance: approximate on {wb_approximate} photo(s); their raws are edited on the \
                 relative white balance scale, where Capture One's change can only be approximated"
            ));
        }
        for (setting, photos) in apply_skipped {
            warnings.push(format!("Capture One {setting}: not applied to {photos} photo(s); they keep the rest of their settings"));
        }
        if *kept_edited_here > 0 {
            warnings.push(format!(
                "Capture One Update Existing: {kept_edited_here} photo(s) may have edits of their own (made here, or on a device the library \
                 syncs with), so a setting they have that the catalog doesn't was left as it is"
            ));
        }
        if !missing_curves.is_empty() {
            let photos = missing_curves.values().fold(0usize, |a, n| a.saturating_add(*n));
            // the most used first
            let mut by_use: Vec<(&String, &usize)> = missing_curves.iter().collect();
            by_use.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
            let named: Vec<&str> = by_use.iter().take(3).map(|(stem, _)| stem.as_str()).collect();
            let n = by_use.len();
            warnings.push(format!(
                "Capture One base curve: {photos} photo(s) use a curve file that isn't installed ({n} curve{}, e.g. {}); they use the default \
                 base tone. After adding the file, import the catalog again: photos with nothing else imported pick the curve up; photos that got \
                 other Capture One settings keep theirs. To give them the curve, import into a new library with the file in place",
                if n == 1 { "" } else { "s" },
                named.join(", ")
            ));
        }
        if *shared_originals > 0 {
            warnings.push(format!(
                "Capture One: {shared_originals} catalog image(s) point to the same original as an earlier image and were put on its record; the record keeps the settings of the last image that points to it"
            ));
        }
        if *not_raw > 0 {
            warnings.push(format!(
                "Capture One base curve: {not_raw} photo(s) have a film curve but were not set up as raws (a file the app can't develop \
                 yet, or one that couldn't be read); no curve or colour was set for them"
            ));
        }
        warnings
    }
}

fn add_one(n: &mut usize) {
    *n = n.saturating_add(1);
}

/// The record the catalog's data goes onto.
pub(crate) fn start_photo(ctx: &MapContext<'_>, src: &CatalogPhoto, from: StartFrom<'_>) -> Started {
    let is_copy = number(&src.image, "masterImage") != 0;
    // a record made here from the catalog alone
    let catalog_only = matches!(from, StartFrom::Catalog { .. });
    // A record this import added, or a Local one untouched since browsing (an offline original
    // never reaches the add step, so it is judged here), holds no edits of the library's own.
    let (existing, fresh) = match &from {
        StartFrom::Library { live, added_now } => (true, *added_now || live.untouched_local()),
        StartFrom::Master { .. } => (false, ctx.capture_one),
        StartFrom::SameContent { .. } => (false, false),
        StartFrom::Catalog { .. } => (false, true),
    };
    let file_name = || Path::new(&src.path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| src.path.clone());
    let mut p = match from {
        StartFrom::Library { live, .. } => live.clone(),
        StartFrom::Master { id, master } => {
            let mut p = master.clone();
            p.id = id;
            p.copy_of = Some(master.id);
            p.embedded = None;
            if ctx.capture_one {
                // nothing of the master's own edits comes along: the copy has the camera's defaults, and only its own
                // variant's settings go on top
                p.develop = Arc::new(p.camera_defaults());
                p.import_look = None;
                p.import_state = None;
                p.before = None;
                p.edited = None;
                p.history.clear();
                p.history_cursor = None;
                p.versions.clear();
            }
            p
        }
        StartFrom::SameContent { id, twin, file } => {
            // Catalogs can contain distinct originals with identical bytes and independent edits.
            let mut p = twin.clone();
            p.id = id;
            p.source = Source::File { path: src.path.clone() };
            p.file_name = file_name();
            // (the twin's baseline is of its own file, and of its own values)
            p.embedded = None;
            // The twin's file has metadata the app wrote into it, and this one is what it was before: the record is of
            // this file. Its content hash is still the one the twin's previews are kept under (the picture is the same).
            if let Some((hash, size)) = file
                && p.content_hash.as_deref().map(crate::sync::base_hash) != Some(hash.as_str())
            {
                let earlier = twin.earlier_content_hash().filter(|h| crate::sync::base_hash(h) == hash.as_str());
                p.content_hash = Some(earlier.unwrap_or_else(|| hash.clone()));
                p.file_size = *size;
                p.rewritten = None;
            }
            p
        }
        StartFrom::Catalog { id } => {
            // Lightroom stores the file's stored size; a record's size is upright, as a probe of the file gives it (a
            // turned photo's crop is oriented against it below, and reading the original later must not turn it)
            let side = |k: &str| number(&src.image, k).clamp(0, i64::from(u32::MAX)) as u32;
            let (w, h) = (side("fileWidth"), side("fileHeight"));
            let turned = lightroom_orientation(text(&src.image, "orientation")).is_some_and(|o| o.swaps_axes());
            let (upright_w, upright_h) = if turned { (h, w) } else { (w, h) };
            let source = Source::File { path: src.path.clone() };
            let mut p = Photo::new(id, source, &file_name(), text(&src.image, "fileFormat"), upright_w, upright_h, ctx.now);
            // (a Capture One variant with a camera model and a film curve of a raw is one, whatever its extension)
            let c1_raw = src.capture_one.as_deref().is_some_and(|c| c.film_curve.is_some());
            // (Lightroom's format says RAW or DNG; Capture One's is the extension)
            if c1_raw || ["RAW", "DNG"].iter().any(|f| p.format.eq_ignore_ascii_case(f)) || crate::import::is_raw_pair_name(&src.path) {
                p.kind = MediaKind::Raw;
            }
            // (Lightroom's own code, RAW or JPG or TIFF, has done its work: the record is named as a read file is)
            if let Some(format) = crate::files::format_of_name(&file_name()) {
                p.format = format;
            }
            p
        }
    };
    // Lightroom gives any photo a Copy Name, not only a virtual copy (some use it as a short title).
    let copy_name = text(&src.image, "copyName");
    let named = if is_copy { Some(copy_name.to_string()) } else { Some(copy_name.to_string()).filter(|n| !n.is_empty()) };
    // (one the library's photo has stays, like the rest of what describes it)
    let kept_name = keeps_own(ctx, existing, fresh) && p.copy_name.as_deref().is_some_and(|n| !n.is_empty()) && p.copy_name != named;
    if !kept_name {
        p.copy_name = named;
    }
    // Offline videos bypass file probing; Lightroom's format still identifies their kind.
    if text(&src.image, "fileFormat").eq_ignore_ascii_case("VIDEO") {
        p.kind = MediaKind::Video;
    }
    // it starts as a photo the add step makes would: its camera (from the catalog, as a probe gives it), then the
    // import defaults (Constrain Crop, a default preset, copyright), so reading its original later changes nothing
    if catalog_only {
        fill_camera(&mut p.meta, &src.image);
        // (Lightroom's rows name no camera: its packet does. One that can't be read is reported where it is merged)
        if !ctx.capture_one
            && !src.xmp.is_empty()
            && let Ok(packet) = lcc_meta::parse_xmp(&src.xmp)
        {
            crate::files::camera_from_packet(&mut p.meta, &packet.metadata);
        }
        // Lightroom doesn't say whether Exif or the maker note gave it the serial number: it is kept as the one that is
        // shown and searched but tells no bodies apart, and reading the file fills in Exif's
        p.meta.maker_serial = text(&src.image, EXIF_CAMERA_SERIAL).to_string();
        // a camera's own correction starts on before the file is read, so these defaults, Lightroom's settings,
        // History and snapshots, and Reset all have it
        let model = Some(text(&src.image, EXIF_CAMERA_MODEL)).filter(|m| !m.is_empty()).unwrap_or(&p.meta.camera_model);
        if p.kind == MediaKind::Raw
            && crate::files::camera_corrects_lens(p.extension(), model)
            // (develop settings replace a default preset's; without them a preset that switches the box on keeps it)
            && !(src.settings.is_empty() && ctx.look.lens_on_without_camera(&p))
        {
            p.embedded_lens = Some(Box::new(crate::files::unread_camera_lens()));
        }
        ctx.look.apply_to(&mut p);
    }
    Started { photo: p, existing, fresh, kept_name }
}

/// Whether what the library's photo already says of itself stays: it is a photo of the library with work of its own,
/// and Update Existing is off.
fn keeps_own(ctx: &MapContext<'_>, existing: bool, fresh: bool) -> bool {
    existing && !fresh && !ctx.update_existing
}

/// How the catalog dates the photo's last edit.
struct EditTime {
    touched: Option<String>,
    /// (no edit date to give it, and nothing to warn about)
    untouched: bool,
}

impl EditTime {
    /// Date a photo that got the catalog's develop settings: at the import when the catalog's time can't be read.
    fn date(&self, m: &mut Mapped, now: &str) {
        if self.untouched {
            return;
        }
        m.untimed |= self.touched.is_none();
        m.photo.edited = Some(self.touched.clone().unwrap_or_else(|| now.to_string()));
    }
}

/// How the stored image lies in the displayed one.
#[derive(Clone, Copy)]
struct Frame {
    orientation: Orientation,
    /// width / height of the stored image
    stored_aspect: f64,
}

/// Put the catalog's data on the record.
pub(crate) fn map_photo(ctx: &MapContext<'_>, src: &CatalogPhoto, started: Started, tally: &mut CaptureOneTally) -> Mapped {
    let Started { photo: p, existing, fresh, kept_name } = started;
    // Every photo Lightroom has carries its edit date (below), so a date alone doesn't say the library edited it:
    // its settings or its History do.
    let library_edits = existing && !fresh && p.edited.is_some() && (p.is_edited() || !p.history.is_empty());
    let keep_develop = library_edits && !ctx.update_existing;
    // A photo the library already had keeps its own rating, flag, label, keywords and caption unless Update
    // Existing is on: changes made in Lightroom since come in only when asked (issue #1591, entry 1; Andrew's
    // decision 2026-12-11). Counted as kept only where they differ from the catalog's.
    let kept_marks = keeps_own(ctx, existing, fresh).then(|| (p.rating, p.flag, p.label, p.meta.keywords.clone(), p.meta.caption.clone()));
    // What else it says of itself stays too, and the catalog fills in only what is empty.
    // (a capture time of its own that is no date is dealt with where it is set, and named there)
    let kept_description =
        keeps_own(ctx, existing, fresh).then(|| (p.meta.clone(), p.captured_stated().filter(|c| settable_capture_time(Some(c))).map(str::to_string)));
    // (a new record has none of its own: a virtual copy starts as its original, whose label is not its)
    let had_label = if existing { p.label } else { None };
    let time = EditTime { touched: touch_time(&src.image), untouched: never_touched(&src.image) };
    let previous_develop = (p.develop.clone(), p.edited.clone());
    let frame = Frame {
        orientation: lightroom_orientation(text(&src.image, "orientation")).unwrap_or_default(),
        stored_aspect: number(&src.image, "fileWidth") as f64 / number(&src.image, "fileHeight") as f64,
    };
    let mut m = Mapped {
        was_local: p.local,
        photo: p,
        keep_develop,
        kept: kept_name,
        untimed: false,
        history_steps: 0,
        snapshots: 0,
        unmapped: Vec::new(),
        settings_warning: None,
        notes: Vec::new(),
    };
    // Lightroom leaves some settings at zero (Clarity, Texture) out of its develop text, so the
    // catalog's settings start from the camera's defaults, not from what the file's XMP (or a
    // default import preset) gave the photo. With no develop text, or one that can't be read,
    // there is nothing to replace them with.
    if fresh
        && !src.settings.is_empty()
        && mapped_settings(
            &src.settings,
            crate::crs::Target::for_photo(&m.photo),
            m.photo.width.max(1) as f64 / m.photo.height.max(1) as f64,
            frame.orientation,
            frame.stored_aspect,
        )
        .is_ok()
    {
        m.photo.develop = Arc::new(m.photo.camera_defaults());
    }
    let curve = capture_one_curve(src, &m, tally);
    // a Capture One variant's settings (partial: what it uses) start from the camera's defaults too
    if fresh && src.settings.is_empty() && src.capture_one.as_deref().is_some_and(|c| !c.is_empty()) {
        let p = &mut m.photo;
        let relative =
            curve.is_none() && p.relative_wb() || curve.is_some() && lcc_catalog::relative_wb_camera_as(p.colour_format(), &p.meta.camera, "lc");
        p.develop = Arc::new(p.camera_defaults_as(relative));
    }
    // a new record (a virtual copy, a duplicate) doesn't inherit a time an earlier import stored unchecked, and the packet's
    // own is read as if there were none
    let is_date = |c: &str| lcc_catalog::dates::normalize_iso(&lcc_catalog::dates::capture_start(c)).is_some();
    let inherited = if existing { None } else { m.photo.captured.take_if(|c| !is_date(c)) };
    merge_packet(ctx, src, frame, &mut m);
    // (it dates what it puts settings on, at the import)
    let packet_dated = m.photo.edited != previous_develop.1;
    let p = &mut m.photo;
    // Lightroom's own caption, over the cached packet's (which can lack it or be older)
    if !src.caption.is_empty() {
        p.meta.caption = src.caption.clone();
    }
    // and its copyright notice and creator (issue #1591, entry 6)
    if !src.rights.copyright.is_empty() {
        p.meta.copyright = src.rights.copyright.clone();
    }
    if !src.rights.creator.is_empty() {
        p.meta.creator = src.rights.creator.clone();
    }
    p.rating = number(&src.image, "rating").clamp(0, 5) as u8;
    p.flag = match number(&src.image, "pick") {
        1 => Flag::Pick,
        -1 => Flag::Reject,
        _ => Flag::None,
    };
    let label = text(&src.image, "colorLabels");
    p.label = ctx.labels.and_then(|l| l.of(label)).unwrap_or_else(|| ctx.catalog.label_from_file(label));
    // (a name that means nothing here says nothing about the label the photo has)
    if p.label.is_none() && !label.trim().is_empty() {
        p.label = had_label;
        m.notes.push(MapNote::LabelNotImported(label.trim().to_string()));
    }
    fill_camera(&mut p.meta, &src.image);
    // A capture time the library can't hold would fail the whole batch at `SetCaptured`, and an
    // impossible date (2026-02-30) would roll over to another day in date grouping: it is left
    // out with a warning (the catalog's value stays in the source catalog). A year or a month
    // alone (`1983`, `1983-04`: a scanned print's date, from its XMP) is kept as stated.
    let captured = text(&src.image, "captureTime");
    if is_date(captured) {
        p.captured = Some(captured.into());
    } else if !captured.is_empty() {
        m.notes.push(MapNote::CaptureTime(captured.into()));
    }
    // (nor does a new record keep one of the packet's that is no date)
    if !existing && let Some(dropped) = p.captured.take_if(|c| !is_date(c)).or(inherited.filter(|_| p.captured.is_none())) {
        m.notes.push(MapNote::InheritedCaptureTime(dropped));
    }
    // (nor, with a position of its own, the mark that its original's was taken away)
    if !existing && p.meta.gps.is_some() {
        p.meta.gps_removed = None;
    }
    if !src.keywords.is_empty() {
        p.meta.keywords = src.keywords.clone();
    }
    // (develop settings count as kept when the library edited them since the catalog's last edit time it took)
    m.kept |= keep_develop && p.edited != time.touched;
    if let Some((own, captured)) = kept_description {
        let from_catalog = (p.meta.clone(), p.captured.clone());
        keep_description(&mut p.meta, own);
        if captured.is_some() {
            p.captured = captured;
        }
        m.kept |= (&p.meta, &p.captured) != (&from_catalog.0, &from_catalog.1);
    }
    if let Some((rating, flag, label, keywords, caption)) = kept_marks {
        m.kept |= p.rating != rating || p.flag != flag || p.label != label || p.meta.keywords != keywords || p.meta.caption != caption;
        (p.rating, p.flag, p.label, p.meta.keywords, p.meta.caption) = (rating, flag, label, keywords, caption);
    }
    // dated from the catalog's develop settings; otherwise from its edit time alone
    let dated = if keep_develop {
        false
    } else if !src.settings.is_empty() {
        lightroom_settings(ctx, src, frame, fresh, &time, &mut m)
    } else if let Some(c1) = src.capture_one.as_deref() {
        capture_one_settings(ctx, c1, curve.as_deref(), fresh, &time, &mut m, tally)
    } else if ctx.capture_one && ctx.update_existing && !fresh {
        // (a variant with no settings left: those it was imported with go back to their defaults)
        capture_one_settings(ctx, &Default::default(), None, fresh, &time, &mut m, tally)
    } else {
        false
    };
    // Lightroom dates every photo at its last edit, settings or not (or settings that can't be read); one edited
    // in the library keeps its own date.
    if !dated && !library_edits {
        match &time.touched {
            Some(t) => m.photo.edited = Some(t.clone()),
            None if time.untouched => {}
            None => m.untimed = true,
        }
    }
    // The cached packet's date stays only if the catalog has none to give and the import did change the settings: what the
    // packet changed, the settings after it can have changed back.
    let from_catalog = if dated { !time.untouched } else { !library_edits && time.touched.is_some() };
    if packet_dated && !fresh && !from_catalog && m.photo.develop == previous_develop.0 {
        m.photo.edited = previous_develop.1.clone();
    }
    if keep_develop {
        (m.photo.develop, m.photo.edited) = previous_develop;
    }
    // Missing files bypass normal-file preparation, including its Local promotion.
    // Import still joins the library, and a virtual copy must inherit that membership.
    m.photo.local = false;
    m
}

/// Put back on `meta` everything that `own`, the library's description of the photo, says: title, place, rights, IPTC
/// text, position (or that it was taken away) and regions. What `own` leaves empty keeps what `meta` has.
fn keep_description(meta: &mut Meta, own: Meta) {
    fn keep(into: &mut String, own: String) {
        if !own.is_empty() {
            *into = own;
        }
    }
    fn keep_all<T>(into: &mut Vec<T>, own: Vec<T>) {
        if !own.is_empty() {
            *into = own;
        }
    }
    // (every field is named, so that a new one has to be placed: kept here, or listed as not part of the description)
    let Meta {
        title,
        headline,
        description_writer,
        category,
        alt_text,
        extended_description,
        location,
        city,
        state,
        country,
        country_code,
        copyright,
        usage_terms,
        copyright_url,
        creator,
        supplemental_categories,
        subject_code,
        regions,
        copyright_status,
        contact,
        gps,
        gps_removed,
        camera: _,
        camera_make: _,
        camera_model: _,
        camera_serial: _,
        lens_make: _,
        lens: _,
        focal_mm: _,
        aperture: _,
        shutter: _,
        exposure_time: _,
        iso: _,
        flash: _,
        exposure_bias: _,
        lens_range: _,
        caption: _,
        keywords: _,
        focus: _,
        source_colour: _,
        image_number: _,
        mechanical_shutter_count: _,
        camera_notes: _,
        maker_serial: _,
        maker_lens: _,
    } = own;
    keep(&mut meta.title, title);
    keep(&mut meta.headline, headline);
    keep(&mut meta.description_writer, description_writer);
    keep(&mut meta.category, category);
    keep(&mut meta.alt_text, alt_text);
    keep(&mut meta.extended_description, extended_description);
    keep(&mut meta.location, location);
    keep(&mut meta.city, city);
    keep(&mut meta.state, state);
    keep(&mut meta.country, country);
    keep(&mut meta.country_code, country_code);
    keep(&mut meta.copyright, copyright);
    keep(&mut meta.usage_terms, usage_terms);
    keep(&mut meta.copyright_url, copyright_url);
    keep(&mut meta.creator, creator);
    keep_all(&mut meta.supplemental_categories, supplemental_categories);
    keep_all(&mut meta.subject_code, subject_code);
    keep_all(&mut meta.regions, regions);
    if copyright_status != CopyrightStatus::Unknown {
        meta.copyright_status = copyright_status;
    }
    if !contact.is_empty() {
        meta.contact = contact;
    }
    if gps.is_some() || gps_removed.is_some() {
        (meta.gps, meta.gps_removed) = (gps, gps_removed);
    }
}

/// Whether `SetCaptured` takes this capture time (none is one).
pub(crate) fn settable_capture_time(c: Option<&str>) -> bool {
    c.is_none_or(lcc_catalog::dates::is_capture_time)
}

/// Leave `p`, a photo of the library with the catalog's data on it, with the capture time the library has `stored`, where
/// that or the new one can't be set. A record an earlier import gave a time that isn't a date keeps it: `SetCaptured`
/// refuses such a time, so setting it would fail the batch, and replacing it would leave an undo that can't put it back.
pub(crate) fn keep_unsettable_capture_time(stored: Option<&str>, p: &mut Photo) -> Option<MapNote> {
    if settable_capture_time(stored) && settable_capture_time(p.captured.as_deref()) {
        return None;
    }
    let note = stored.filter(|_| p.captured.as_deref() != stored).map(|s| MapNote::LibraryCaptureTimeKept(s.into()));
    p.captured = stored.map(str::to_string);
    note
}

/// The packet the catalog keeps a copy of (`Adobe_AdditionalMetadata`), read as a sidecar's is for photo `p`. `None`: there is
/// none.
fn packet(src: &CatalogPhoto, frame: Frame, p: &Photo) -> Option<Result<crate::sidecar::SidecarData, String>> {
    if src.xmp.is_empty() {
        return None;
    }
    let mut sc = match lcc_meta::parse_xmp(&src.xmp) {
        Ok(mut d) => {
            // Lightroom's "not set" value (-999999) in the cached packet means no value, as in the develop text:
            // removed before the settings are read, because an old process version's field (Shadows) is
            // converted on reading and would no longer be recognisable afterwards (Blacks +100)
            strip_unset_crs_fields(&mut d);
            crate::sidecar::sidecar_from_xmp(&d, crate::crs::Target::for_photo(p))
        }
        Err(e) => return Some(Err(e.to_string())),
    };
    if let Some(crate::sidecar::DevelopPatch::Partial(partial)) = &mut sc.develop {
        strip_xmp_sentinels(partial);
        // its crop, spots and masks are on the stored image, as in the develop text
        let photo_aspect = f64::from(p.width) / f64::from(p.height);
        crate::sidecar::orient_lightroom_patch(partial, frame.orientation, frame.stored_aspect, photo_aspect);
    }
    Some(Ok(sc))
}

/// Put the cached packet on the record.
fn merge_packet(ctx: &MapContext<'_>, src: &CatalogPhoto, frame: Frame, m: &mut Mapped) {
    match packet(src, frame, &m.photo) {
        Some(Ok(sc)) => {
            // (the cached packet's own saved settings that could not be read: the typed warning in the report's
            // `settingsWarnings` and the plain line among its `warnings`)
            if let Some(mut w) = sc.settings_warning(|| format!("Lightroom catalog image {}", src.source_id)) {
                w.path = format!("image {}", src.source_id);
                w.photo = Some(m.photo.id.0);
                m.settings_warning = Some(w);
                m.notes.extend(sc.settings_problem(&format!("image {} XMP", src.source_id)).map(MapNote::PacketSettings));
            }
            crate::sidecar::merge_into(&mut m.photo, &sc, ctx.now);
        }
        Some(Err(e)) => m.notes.push(MapNote::PacketUnreadable(e)),
        None => {}
    }
}

/// What a History step or a snapshot says nothing of: the camera's defaults with the cached packet on them, which is what the
/// catalog's settings go onto the first time it is imported. Not the settings the photo (or a copy's master) has now: a step
/// that leaves a setting out had it at zero, and importing the catalog again would give it today's value.
fn steps_base(ctx: &MapContext<'_>, src: &CatalogPhoto, frame: Frame, p: &Photo) -> Arc<lcc_develop::DevelopSettings> {
    let mut plain = p.clone();
    plain.develop = Arc::new(p.camera_defaults());
    if let Some(Ok(sc)) = packet(src, frame, &plain) {
        crate::sidecar::merge_into(&mut plain, &sc, ctx.now);
    }
    plain.develop
}

/// Lightroom's develop settings, History and snapshots. Returns whether the settings could be applied, and so dated the
/// photo.
fn lightroom_settings(ctx: &MapContext<'_>, src: &CatalogPhoto, frame: Frame, fresh: bool, time: &EditTime, m: &mut Mapped) -> bool {
    let Frame { orientation, stored_aspect } = frame;
    let target = crate::crs::Target::for_photo(&m.photo);
    let aspect = m.photo.width.max(1) as f64 / m.photo.height.max(1) as f64;
    let base = m.photo.develop.clone();
    // (the current settings, every History step and every snapshot alike)
    let own_lens = crate::files::photo_corrects_lens(&m.photo);
    let own = |mapped: Result<(Value, Vec<String>), String>| {
        mapped.map(|(mut partial, unknown)| {
            crate::crs::keep_own_lens_correction(&mut partial, own_lens);
            (partial, unknown)
        })
    };
    let mapped = mapped_settings_from(&src.settings, src.as_shot_white, target, aspect, orientation, stored_aspect);
    // Lightroom's own switch, on: the photo's edit, not the camera's default
    let adobe_on = mapped.as_ref().is_ok_and(|(v, _)| crate::crs::turns_lens_on(v));
    let has_steps = !(src.history.is_empty() && src.snapshots.is_empty());
    // (settings with no counterpart that only a History step or a snapshot has are reported like the photo's own)
    let elsewhere = std::cell::RefCell::new(Vec::new());
    let step = |t: &str| {
        let mapped = own(mapped_settings(t, target, aspect, orientation, stored_aspect));
        if let Ok((_, unknown)) = &mapped {
            elsewhere.borrow_mut().extend(unknown.iter().cloned());
        }
        mapped
    };
    let steps_base = if has_steps && !fresh && mapped.is_ok() { steps_base(ctx, src, frame, &m.photo) } else { base.clone() };
    let mut dated = false;
    match apply_mapped(&base, own(mapped)) {
        Ok((develop, unknown)) => {
            m.photo.develop = Arc::new(develop);
            time.date(m, ctx.now);
            dated = true;
            m.unmapped = unknown;
        }
        Err(e) => m.notes.push(MapNote::SettingsUnreadable(e)),
    }
    let (steps, skipped, left_out) = history_steps(&src.history, &steps_base, &m.photo.develop, step);
    if skipped > 0 {
        m.notes.push(MapNote::HistoryUnreadable(skipped));
    }
    if left_out > 0 {
        m.notes.push(MapNote::HistoryTrimmed(left_out));
    }
    if !steps.is_empty() {
        m.history_steps = steps.len();
        m.photo.history = steps;
        // (the position was one in the History that is replaced; the photo is at the new one's end)
        m.photo.history_cursor = None;
    }
    let (versions, skipped) = snapshot_versions(&src.snapshots, &steps_base, ctx.now, step);
    if skipped > 0 {
        m.notes.push(MapNote::SnapshotsUnreadable(skipped));
    }
    if !versions.is_empty() {
        m.snapshots = versions.len();
        m.photo.versions = versions;
    }
    for key in elsewhere.into_inner() {
        if !m.unmapped.contains(&key) {
            m.unmapped.push(key);
        }
    }
    // (kept until here so History and snapshots read the photo as one whose camera corrects it)
    if adobe_on && m.photo.embedded_lens.as_deref() == Some(&crate::files::unread_camera_lens()) {
        m.photo.embedded_lens = None;
    }
    dated
}

/// The installed base curve of a raw's Capture One film curve.
///
/// a raw's Capture One film curve becomes the base curve of the same name when that file is installed, and the
/// raw is then developed with the app's own colour; otherwise it keeps the default base tone and colour, and the
/// curve is reported (a photo that isn't developed as a raw is reported on its own line)
fn capture_one_curve(src: &CatalogPhoto, m: &Mapped, tally: &mut CaptureOneTally) -> Option<String> {
    let c1 = src.capture_one.as_deref()?;
    if !src.settings.is_empty() || m.keep_develop {
        return None;
    }
    let stem = c1.film_curve.as_deref()?;
    if !m.photo.develops_raw() {
        add_one(&mut tally.not_raw);
        return None;
    }
    let found = capture_one_curve_installed(stem, &mut tally.rescanned);
    if found.is_none() {
        add_one(tally.missing_curves.entry(stem.to_string()).or_default());
    }
    found
}

/// A Capture One variant's develop settings. Returns whether it had any that apply, and so dated the photo.
fn capture_one_settings(
    ctx: &MapContext<'_>,
    c1: &crate::capture_one_develop::CaptureOneDevelop,
    curve: Option<&str>,
    fresh: bool,
    time: &EditTime,
    m: &mut Mapped,
    tally: &mut CaptureOneTally,
) -> bool {
    let p = &mut m.photo;
    // Update Existing takes the catalog's settings, so one put back to its default in Capture One since the last import
    // goes back here too: a catalog says nothing of a setting at its default. Only on a photo with no edit of the
    // person's own, as far as that can be told (no History, and no other device to have made one): an import records no
    // History, and what the person set can't be told from what an earlier import set. Not when the layers, or a value of
    // this variant's, could not be read: saying nothing then means nothing.
    let mut reset = false;
    let mut left_here = None;
    if ctx.update_existing && !fresh && ctx.develop_read && !c1.unreadable {
        use crate::capture_one_develop::reset_to_baseline;
        let look = p.import_defaults();
        let relative = if curve.is_some() || look.profile.camera == "lc" {
            lcc_catalog::relative_wb_camera_as(p.colour_format(), &p.meta.camera, "lc")
        } else {
            p.relative_wb()
        };
        let camera = p.camera_defaults_as(relative);
        // The import's look stays the baseline where there is nothing to take back from it, and where it is a film
        // curve's own (the camera's defaults and a profile). Any other holds a default preset's values, which a variant
        // with settings never had.
        let untouched = reset_to_baseline(&p.develop, &look) == *p.develop;
        let curve_look = curve.is_some() && lcc_develop::DevelopSettings { profile: look.profile.clone(), ..camera.clone() } == look;
        let mut back = reset_to_baseline(&p.develop, if untouched || curve_look { &look } else { &camera });
        // (a curve the catalog still names and this computer hasn't got was not reset: the photo keeps the one it has)
        if curve.is_none() && c1.film_curve.is_some() && !p.develop.profile.base_curve.is_empty() {
            back.profile = p.develop.profile.clone();
        }
        if back != *p.develop {
            if p.history.is_empty() && !ctx.synced {
                reset = true;
                p.develop = Arc::new(back);
            } else {
                left_here = Some(back);
            }
        }
    }
    // what the variant uses that isn't imported is reported for it, settings applied or not
    let target = if curve.is_some() { crate::crs::Target::for_photo_as(p, "lc") } else { crate::crs::Target::for_photo(p) };
    // (a rendered file's exposure is converted: Capture One's acts on its encoded values; a raw's, even one shown from
    // its preview, is taken as it is)
    let rendered = p.kind == MediaKind::Image;
    // (a photo that gets a curve is developed as the app's own colour, not through a profile of the user's: its
    // white balance is converted through the camera database alone, not measured against an as-shot white the
    // app may have read under such a profile)
    let as_shot = if curve.is_some() { None } else { p.as_shot_wb };
    let (mut partial, unknown) = crate::capture_one_develop::partial_for(c1, target, as_shot, rendered);
    // (the positive Saturation on a rendered file has a line of its own below)
    for setting in unknown.iter().filter(|u| !c1.not_imported.contains(u) && u.as_str() != crate::capture_one_develop::SATURATION_POSITIVE_RENDERED) {
        add_one(tally.apply_skipped.entry(setting.clone()).or_default());
    }
    if rendered && c1.exposure.is_some_and(crate::capture_one_develop::exposure_is_approximate) {
        add_one(&mut tally.exposure_approximate);
    }
    let approximate = crate::capture_one_develop::approximate(c1, rendered);
    for (used, n) in [
        (approximate.highlight, &mut tally.highlight_approximate),
        (approximate.shadow, &mut tally.shadow_approximate),
        (approximate.saturation_as_vibrance, &mut tally.saturation_as_vibrance),
        (approximate.saturation_rendered, &mut tally.saturation_rendered),
        (unknown.iter().any(|u| u == crate::capture_one_develop::SATURATION_POSITIVE_RENDERED), &mut tally.saturation_unimported),
    ] {
        if used {
            add_one(n);
        }
    }
    if let Some(id) = curve {
        let profile = serde_json::json!({"profile": {"camera": "lc", "base_curve": id}});
        if fresh || !p.is_edited() {
            // Capture One's base look for a raw, the camera's own curve with the app's colour (and the as-shot
            // white balance that goes with it), is the photo's baseline, not an edit: Reset returns to it, and
            // a photo with nothing else imported stays unedited. A curve the variant chose itself goes on top
            // of it as an edit; when the camera's own curve isn't installed the baseline has the colour only.
            let baseline = if c1.film_curve_own {
                c1.film_curve_default.as_deref().and_then(|stem| capture_one_curve_installed(stem, &mut tally.rescanned))
            } else {
                Some(id.to_string())
            };
            let mut base_profile = serde_json::json!({"camera": "lc"});
            if let (Some(base), Some(map)) = (&baseline, base_profile.as_object_mut()) {
                map.insert("base_curve".into(), base.clone().into());
            }
            let relative = lcc_catalog::relative_wb_camera_as(p.colour_format(), &p.meta.camera, "lc");
            let look = Arc::new(lcc_develop::apply_partial(&p.camera_defaults_as(relative), &serde_json::json!({"profile": base_profile}), 1.0));
            p.import_look = Some(look.clone());
            p.develop = look;
            if baseline.as_deref() != Some(id)
                && let Some(map) = partial.as_object_mut()
            {
                map.insert("profile".into(), serde_json::json!({"base_curve": id}));
            }
        } else if let (Some(map), Some(extra)) = (partial.as_object_mut(), profile.as_object()) {
            // a photo edited here that is updated: the curve and colour are applied as edits
            map.extend(extra.clone());
        }
    }
    if target == crate::crs::Target::RawRelative && partial.get("wb").is_some() {
        add_one(&mut tally.wb_approximate);
    }
    let applies = partial.as_object().is_some_and(|o| !o.is_empty());
    if applies {
        p.develop = Arc::new(lcc_develop::apply_partial(&p.develop, &partial, 1.0));
    }
    // (counted only where taking them back would have made a difference)
    if left_here.is_some_and(|back| lcc_develop::apply_partial(&back, &partial, 1.0) != *p.develop) {
        add_one(&mut tally.kept_edited_here);
    }
    let dated = applies || reset;
    if dated {
        time.date(m, ctx.now);
    }
    m.unmapped = unknown;
    dated
}

#[cfg(test)]
mod keep_description_tests {
    use lcc_catalog::{CopyrightStatus, Meta};

    /// Every field of the library's description stays over what a catalog says, and what the library leaves empty is filled.
    #[test]
    fn every_field_of_the_librarys_description_stays() {
        let described = |tag: &str, at: f64| {
            let s = |field: &str| format!("{tag} {field}");
            Meta {
                title: s("title"),
                headline: s("headline"),
                description_writer: s("writer"),
                category: s("category"),
                alt_text: s("alt"),
                extended_description: s("extended"),
                location: s("location"),
                city: s("city"),
                state: s("state"),
                country: s("country"),
                country_code: s("code"),
                copyright: s("copyright"),
                usage_terms: s("usage"),
                copyright_url: s("url"),
                creator: s("creator"),
                supplemental_categories: vec![s("supplemental")],
                subject_code: vec![s("subject")],
                regions: vec![lcc_meta::Region {
                    rect: Default::default(),
                    kind: lcc_meta::RegionKind::Face,
                    name: Some(s("name")),
                    description: None,
                }],
                copyright_status: if at < 0.0 { CopyrightStatus::PublicDomain } else { CopyrightStatus::Copyrighted },
                contact: lcc_meta::CreatorContact { email: s("email"), ..Default::default() },
                gps: Some((at, at)),
                ..Default::default()
            }
        };
        let (own, catalogs) = (described("own", 1.0), described("catalog", -1.0));
        let mut meta = catalogs.clone();
        super::keep_description(&mut meta, own.clone());
        assert_eq!(meta, own);
        let mut meta = catalogs.clone();
        super::keep_description(&mut meta, Meta::default());
        assert_eq!(meta, catalogs, "an empty field takes the catalog's");
        // a position the user took away stays away
        let mut meta = catalogs.clone();
        super::keep_description(&mut meta, Meta { gps_removed: Some((3.0, 3.0)), ..Default::default() });
        assert_eq!((meta.gps, meta.gps_removed), (None, Some((3.0, 3.0))));
    }
}

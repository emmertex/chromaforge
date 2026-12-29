//! A photo record as an import saves it, compares it and puts it back (the journal's records: [`crate::imports`]).
//!
//! Every field of a [`Photo`] and of its [`Meta`] is in exactly one of three classes, and [`split`] is the one place that
//! says which:
//!
//! | class | what it is | in [`fp`] | a restore takes it from |
//! |---|---|---|---|
//! | [`Compared`] | what the user (or an import) says about the photo: rating, flag, keywords, GPS, the edit history, ... and **every field nobody classified** | yes | the before-image |
//! | [`Restored`] | `develop` and `local_baseline`: put back, but not compared, because a compared field stands guard (`develop`: `edited`, `history`, `history_cursor`; `local_baseline`: `local`) | no | the before-image |
//! | [`Kept`] | which photo it is; facts about the file and the app's own scans and links: where the file is, its size, what the camera said, analyses, export times, the sidecar's state | no | the current record |
//!
//! Why `develop` is not compared: the app rewrites it by itself after an import (the background Upright analysis, Find
//! Skin, Find Retouch Parts, the lens refresh, the profile move after a store merge, merged background results), each
//! time with the old `edited` and no History step (with two exceptions that do change a compared field and so make the photo
//! read as changed, the safe direction: a merged background result is also put into the History steps that hold the same
//! thing, and dropping a wrong lens stand-in rewrites History), while an edit by the user sets `edited` and adds a step. So a change of
//! `develop` that has no change of `edited` or `history` beside it is the app's, and is not "changed since".
//!
//! Three things are built on it, none of which names a field again:
//!
//! - [`fp`], a 64-bit hash of the compared fields ([`crate::record_hash`] says how it is made and what keeps it stable);
//! - [`restored`] and [`updated`], the merge of two records into one that replaces a photo, and [`is_unchanged`], whether
//!   an update would change anything;
//! - [`Catalog::replace_photo_ops`], the ops that put a merged record in the place of the photo.

use std::sync::Arc;

use lcc_develop::DevelopSettings;
use serde::Serialize;
use serde::ser::{SerializeSeq, Serializer};

use crate::record_hash;
use crate::{Analysis, Catalog, CullReport, MediaKind, SensorNoiseRecord, Source};
use crate::{CatalogError, ColorLabel, CopyrightStatus, Flag, HistoryStep, MakerLens, MergeSources, Meta, Op, Photo, PhotoId, Version, VideoMeta};

/// The three parts of a record, by reference.
#[derive(Debug)]
pub struct Parts<'a> {
    pub compared: Compared<'a>,
    pub restored: Restored<'a>,
    pub kept: Kept<'a>,
}

/// The photo's `versions`, as compared. Serialized (for [`fp`]) without the entries marked `auto` (the app adds one
/// whenever the user leaves a photo whose edits differ from its latest version, so a look at an imported photo must not
/// make it "changed since"), but with every other field of the rest, `created` included. Equality ([`is_unchanged`])
/// ignores the `auto` entries too, and compares the others by name and settings (not by `created`, which is the time of
/// the import), the settings by [`DevelopSettings::same_ignoring_analyses`].
#[derive(Debug)]
pub struct Versions<'a>(pub &'a Vec<Version>);

impl PartialEq for Versions<'_> {
    fn eq(&self, other: &Self) -> bool {
        let mut a = self.0.iter().filter(|v| !v.auto);
        let mut b = other.0.iter().filter(|v| !v.auto);
        loop {
            match (a.next(), b.next()) {
                (None, None) => return true,
                (Some(x), Some(y)) if x.name == y.name && x.settings.same_ignoring_analyses(&y.settings) => {}
                _ => return false,
            }
        }
    }
}

impl Serialize for Versions<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        // (not through `Version`'s own `Serialize`, which writes the settings by reference inside a checkpoint)
        #[derive(Serialize)]
        struct Entry<'a> {
            name: &'a String,
            created: &'a String,
            settings: &'a DevelopSettings,
        }
        let mut seq = s.serialize_seq(None)?;
        for v in self.0.iter().filter(|v| !v.auto) {
            let Version { name, created, settings, auto: _ } = v;
            seq.serialize_element(&Entry { name, created, settings })?;
        }
        seq.end()
    }
}

/// The photo's `history`, as compared.
#[derive(Debug, PartialEq)]
pub struct History<'a>(pub &'a Vec<HistoryStep>);

impl Serialize for History<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Entry<'a> {
            label: &'a String,
            settings: &'a DevelopSettings,
            batch: &'a Option<u64>,
        }
        let mut seq = s.serialize_seq(Some(self.0.len()))?;
        for step in self.0.iter() {
            let HistoryStep { label, settings, batch } = step;
            seq.serialize_element(&Entry { label, settings, batch })?;
        }
        seq.end()
    }
}

/// A settings field that may be absent (`before`, `import_look`, `import_state`), as compared.
#[derive(Debug, PartialEq)]
pub struct OptSettings<'a>(pub &'a Option<Arc<DevelopSettings>>);

impl Serialize for OptSettings<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        // (the settings themselves, never the by-reference form that a checkpoint writes: the hash must not depend on
        // what the thread is doing)
        match self.0 {
            Some(v) => s.serialize_some(v.as_ref()),
            None => s.serialize_none(),
        }
    }
}

// ---- the classes

#[derive(Debug, PartialEq, Serialize)]
pub struct Compared<'a> {
    pub captured: &'a Option<String>,
    pub captured_fallback: &'a Option<String>,
    pub imported: &'a String,
    pub rating: &'a u8,
    pub flag: &'a Flag,
    pub label: &'a Option<ColorLabel>,
    pub edited: &'a Option<String>,
    pub versions: Versions<'a>,
    pub history: History<'a>,
    pub history_cursor: &'a Option<usize>,
    pub deleted: &'a bool,
    pub local: &'a bool,
    pub copy_of: &'a Option<PhotoId>,
    pub copy_name: &'a Option<String>,
    pub import_look: OptSettings<'a>,
    pub import_state: OptSettings<'a>,
    pub before: OptSettings<'a>,
    pub merge_sources: &'a Option<Box<MergeSources>>,
    pub video: &'a Option<VideoMeta>,
    pub meta: MetaCompared<'a>,
}

#[derive(Debug)]
pub struct Restored<'a> {
    pub develop: &'a Arc<DevelopSettings>,
    pub local_baseline: &'a Option<u64>,
}

#[derive(Debug)]
pub struct Kept<'a> {
    /// Which photo it is, not something said about it: an import hashes a planned record before its id is given out.
    pub id: &'a PhotoId,
    pub source: &'a Source,
    pub file_name: &'a String,
    pub kind: &'a MediaKind,
    pub format: &'a String,
    pub width: &'a u32,
    pub height: &'a u32,
    pub file_size: &'a u64,
    pub duration: &'a Option<f64>,
    pub as_shot_wb: &'a Option<(f64, f64)>,
    pub content_hash: &'a Option<String>,
    pub companion_jpeg: &'a Option<String>,
    pub sensor_noise: &'a Option<SensorNoiseRecord>,
    pub embedded_lens: &'a Option<Box<lcc_develop::EmbeddedLens>>,
    pub exported: &'a Option<String>,
    pub analysis: &'a Option<Analysis>,
    pub cull_report: &'a Option<Box<CullReport>>,
    pub preview_only: &'a Option<String>,
    pub preview_checked: &'a String,
    pub sha1: &'a Option<String>,
    pub xmp: &'a Option<crate::xmp_state::XmpStamp>,
    pub embedded: &'a Option<crate::embedded_state::EmbeddedStamp>,
    pub rewritten: &'a Option<Box<crate::Rewritten>>,
    pub plugin_fields: &'a std::collections::BTreeMap<String, serde_json::Value>,
    pub meta: MetaKept<'a>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct MetaCompared<'a> {
    pub location: &'a String,
    pub city: &'a String,
    pub state: &'a String,
    pub country: &'a String,
    pub country_code: &'a String,
    pub gps: &'a Option<(f64, f64)>,
    pub gps_removed: &'a Option<(f64, f64)>,
    pub title: &'a String,
    pub headline: &'a String,
    pub caption: &'a String,
    pub description_writer: &'a String,
    pub category: &'a String,
    pub supplemental_categories: &'a Vec<String>,
    pub subject_code: &'a Vec<String>,
    pub alt_text: &'a String,
    pub extended_description: &'a String,
    pub copyright: &'a String,
    pub copyright_status: &'a CopyrightStatus,
    pub usage_terms: &'a String,
    pub copyright_url: &'a String,
    pub creator: &'a String,
    pub contact: &'a lcc_meta::CreatorContact,
    pub keywords: &'a Vec<String>,
    pub regions: &'a Vec<lcc_meta::Region>,
}

#[derive(Debug)]
pub struct MetaKept<'a> {
    pub camera: &'a String,
    pub camera_make: &'a String,
    pub camera_model: &'a String,
    pub camera_serial: &'a String,
    pub lens_make: &'a String,
    pub lens: &'a String,
    pub focal_mm: &'a Option<f32>,
    pub aperture: &'a Option<f32>,
    pub shutter: &'a String,
    pub exposure_time: &'a Option<f64>,
    pub iso: &'a Option<u32>,
    pub flash: &'a Option<bool>,
    pub exposure_bias: &'a Option<f32>,
    pub lens_range: &'a Option<(f32, f32)>,
    pub focus: &'a Option<lcc_meta::FocusPoint>,
    pub source_colour: &'a Option<lcc_meta::SourceColour>,
    pub image_number: &'a Option<u32>,
    pub mechanical_shutter_count: &'a Option<u32>,
    pub camera_notes: &'a Option<Box<lcc_meta::CameraNotes>>,
    pub maker_serial: &'a String,
    pub maker_lens: &'a Option<MakerLens>,
}

// ---- the one place that classifies

/// The three parts of a photo record, by class. The one place that says which class a field is in.
///
/// Every field of [`Photo`] and of [`Meta`] is named below, with no `..`: a field added to either is a compile error here
/// (and in [`join`], which builds a [`Photo`] from the parts) until someone puts it in a class. A field nobody has an
/// opinion on goes in [`Compared`].
pub fn split(p: &Photo) -> Parts<'_> {
    let Photo {
        id,
        source,
        file_name,
        kind,
        format,
        width,
        height,
        file_size,
        captured,
        captured_fallback,
        imported,
        meta,
        rating,
        flag,
        label,
        develop,
        edited,
        versions,
        history,
        history_cursor,
        deleted,
        local,
        duration,
        as_shot_wb,
        content_hash,
        companion_jpeg,
        sensor_noise,
        embedded_lens,
        copy_of,
        copy_name,
        import_look,
        import_state,
        before,
        exported,
        merge_sources,
        analysis,
        cull_report,
        preview_only,
        preview_checked,
        local_baseline,
        sha1,
        xmp,
        embedded,
        rewritten,
        plugin_fields,
        video,
    } = p;
    let Meta {
        camera,
        camera_make,
        camera_model,
        camera_serial,
        lens_make,
        lens,
        focal_mm,
        aperture,
        shutter,
        exposure_time,
        iso,
        flash,
        exposure_bias,
        lens_range,
        location,
        city,
        state,
        country,
        country_code,
        gps,
        gps_removed,
        title,
        headline,
        caption,
        description_writer,
        category,
        supplemental_categories,
        subject_code,
        alt_text,
        extended_description,
        copyright,
        copyright_status,
        usage_terms,
        copyright_url,
        creator,
        contact,
        keywords,
        regions,
        focus,
        source_colour,
        image_number,
        mechanical_shutter_count,
        camera_notes,
        maker_serial,
        maker_lens,
    } = meta;
    Parts {
        compared: Compared {
            captured,
            captured_fallback,
            imported,
            rating,
            flag,
            label,
            edited,
            versions: Versions(versions),
            history: History(history),
            history_cursor,
            deleted,
            local,
            copy_of,
            copy_name,
            import_look: OptSettings(import_look),
            import_state: OptSettings(import_state),
            before: OptSettings(before),
            merge_sources,
            video,
            meta: MetaCompared {
                location,
                city,
                state,
                country,
                country_code,
                gps,
                gps_removed,
                title,
                headline,
                caption,
                description_writer,
                category,
                supplemental_categories,
                subject_code,
                alt_text,
                extended_description,
                copyright,
                copyright_status,
                usage_terms,
                copyright_url,
                creator,
                contact,
                keywords,
                regions,
            },
        },
        restored: Restored { develop, local_baseline },
        kept: Kept {
            id,
            source,
            file_name,
            kind,
            format,
            width,
            height,
            file_size,
            duration,
            as_shot_wb,
            content_hash,
            companion_jpeg,
            sensor_noise,
            embedded_lens,
            exported,
            analysis,
            cull_report,
            preview_only,
            preview_checked,
            sha1,
            xmp,
            embedded,
            rewritten,
            plugin_fields,
            meta: MetaKept {
                camera,
                camera_make,
                camera_model,
                camera_serial,
                lens_make,
                lens,
                focal_mm,
                aperture,
                shutter,
                exposure_time,
                iso,
                flash,
                exposure_bias,
                lens_range,
                focus,
                source_colour,
                image_number,
                mechanical_shutter_count,
                camera_notes,
                maker_serial,
                maker_lens,
            },
        },
    }
}

/// A photo record made of the compared and restored fields of `c` and `r` and the kept fields of `k`.
pub fn join(c: &Compared<'_>, r: &Restored<'_>, k: &Kept<'_>) -> Photo {
    Photo {
        id: own(k.id),
        source: own(k.source),
        file_name: own(k.file_name),
        kind: own(k.kind),
        format: own(k.format),
        width: own(k.width),
        height: own(k.height),
        file_size: own(k.file_size),
        captured: own(c.captured),
        captured_fallback: own(c.captured_fallback),
        imported: own(c.imported),
        meta: Meta {
            camera: own(k.meta.camera),
            camera_make: own(k.meta.camera_make),
            camera_model: own(k.meta.camera_model),
            camera_serial: own(k.meta.camera_serial),
            lens_make: own(k.meta.lens_make),
            lens: own(k.meta.lens),
            focal_mm: own(k.meta.focal_mm),
            aperture: own(k.meta.aperture),
            shutter: own(k.meta.shutter),
            exposure_time: own(k.meta.exposure_time),
            iso: own(k.meta.iso),
            flash: own(k.meta.flash),
            exposure_bias: own(k.meta.exposure_bias),
            lens_range: own(k.meta.lens_range),
            location: own(c.meta.location),
            city: own(c.meta.city),
            state: own(c.meta.state),
            country: own(c.meta.country),
            country_code: own(c.meta.country_code),
            gps: own(c.meta.gps),
            gps_removed: own(c.meta.gps_removed),
            title: own(c.meta.title),
            headline: own(c.meta.headline),
            caption: own(c.meta.caption),
            description_writer: own(c.meta.description_writer),
            category: own(c.meta.category),
            supplemental_categories: own(c.meta.supplemental_categories),
            subject_code: own(c.meta.subject_code),
            alt_text: own(c.meta.alt_text),
            extended_description: own(c.meta.extended_description),
            copyright: own(c.meta.copyright),
            copyright_status: own(c.meta.copyright_status),
            usage_terms: own(c.meta.usage_terms),
            copyright_url: own(c.meta.copyright_url),
            creator: own(c.meta.creator),
            contact: own(c.meta.contact),
            keywords: own(c.meta.keywords),
            regions: own(c.meta.regions),
            focus: own(k.meta.focus),
            source_colour: own(k.meta.source_colour),
            image_number: own(k.meta.image_number),
            mechanical_shutter_count: own(k.meta.mechanical_shutter_count),
            camera_notes: own(k.meta.camera_notes),
            maker_serial: own(k.meta.maker_serial),
            maker_lens: own(k.meta.maker_lens),
        },
        rating: own(c.rating),
        flag: own(c.flag),
        label: own(c.label),
        develop: own(r.develop),
        edited: own(c.edited),
        versions: own(c.versions.0),
        history: own(c.history.0),
        history_cursor: own(c.history_cursor),
        deleted: own(c.deleted),
        local: own(c.local),
        duration: own(k.duration),
        as_shot_wb: own(k.as_shot_wb),
        content_hash: own(k.content_hash),
        companion_jpeg: own(k.companion_jpeg),
        sensor_noise: own(k.sensor_noise),
        embedded_lens: own(k.embedded_lens),
        copy_of: own(c.copy_of),
        copy_name: own(c.copy_name),
        import_look: own(c.import_look.0),
        import_state: own(c.import_state.0),
        before: own(c.before.0),
        exported: own(k.exported),
        merge_sources: own(c.merge_sources),
        analysis: own(k.analysis),
        cull_report: own(k.cull_report),
        preview_only: own(k.preview_only),
        preview_checked: own(k.preview_checked),
        local_baseline: own(r.local_baseline),
        sha1: own(k.sha1),
        xmp: own(k.xmp),
        embedded: own(k.embedded),
        rewritten: own(k.rewritten),
        plugin_fields: own(k.plugin_fields),
        video: own(c.video),
    }
}

fn own<T: Clone>(v: &T) -> T {
    v.clone()
}

// ---- fp

/// Why no hash could be made of a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FpError {
    /// A part of the record could not be reduced (a `Serialize` that failed).
    #[error("the record could not be reduced to a hash")]
    Unreducible,
}

/// The hash of the compared fields of `p`: the value an import stores for a photo it added or updated, and compares with the
/// live record later to tell whether the user changed the photo since.
///
/// SipHash-1-3 (128-bit output, fixed keys, folded to 64 bits) over a canonical encoding that does not depend on the
/// order fields are declared or maps are walked in, on how a number is written, or on the integer width of a field; see
/// [`crate::record_hash`] for the encoding and for what a change to [`Photo`] does to it. The same record gives the same
/// value in every build, on every platform and across restarts (fixed vectors in the catalog's tests pin it).
///
/// The hash is of the record **as given**: a photo that is about to be added with more than [`crate::HISTORY_LIMIT`]
/// History steps has them cut by `AddPhoto`, so hash it with [`fp_when_added`].
pub fn fp(p: &Photo) -> Result<u64, FpError> {
    record_hash::node(&split(p).compared).map(record_hash::Node::fold).map_err(|_| FpError::Unreducible)
}

/// [`fp`] of `p` as `AddPhoto` leaves it: with its History cut to the limit by [`Photo::trim_history`], the one function
/// that does it for `AddPhoto`, `SetHistory` and the merges here.
pub fn fp_when_added(p: &Photo) -> Result<u64, FpError> {
    if p.history.len() > crate::HISTORY_LIMIT {
        let mut c = p.clone();
        c.trim_history();
        fp(&c)
    } else {
        fp(p)
    }
}

// ---- merges

/// Why two records could not be merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MergeError {
    /// The two records are of different photos: a before-image or a planned record is never put on another photo.
    #[error("the records are of different photos ({from:?} and {current:?})")]
    DifferentPhotos { from: PhotoId, current: PhotoId },
}

fn same_photo(from: &Photo, current: &Photo) -> Result<(), MergeError> {
    if from.id == current.id { Ok(()) } else { Err(MergeError::DifferentPhotos { from: from.id, current: current.id }) }
}

/// The record a restore puts back: the compared and restored fields of the before-image, the kept fields of the current
/// record. `before` is put back exactly: its `gps_removed` mark too, and the History it was saved with.
pub fn restored(before: &Photo, current: &Photo) -> Result<Photo, MergeError> {
    same_photo(before, current)?;
    let (b, c) = (split(before), split(current));
    let mut p = join(&b.compared, &b.restored, &c.kept);
    p.trim_history();
    Ok(p)
}

/// The record an update puts in the place of `live`: the compared and restored fields of `planned` (what the source says,
/// made on top of the live record), the kept fields of `live`, `gps_removed` by the rule of `Op::SetMeta` (a cleared
/// position stays cleared, [`Meta::gps_removed_after`]), and the History cut to its limit as `AddPhoto` does.
pub fn updated(planned: &Photo, live: &Photo) -> Result<Photo, MergeError> {
    same_photo(planned, live)?;
    let (a, l) = (split(planned), split(live));
    let mut p = join(&a.compared, &a.restored, &l.kept);
    p.meta.gps_removed = Meta::gps_removed_after(live.meta.gps, p.meta.gps, live.meta.gps_removed);
    p.trim_history();
    Ok(p)
}

/// Whether replacing `live` with `merged` would change nothing that an import is about: every compared field is the same
/// (the snapshots by name and settings, not by `created`; automatic versions not at all) and so is `develop`
/// ([`DevelopSettings::same_ignoring_analyses`]: the background analyses are not a change). Such a photo gets no update
/// and no before-image.
pub fn is_unchanged(live: &Photo, merged: &Photo) -> bool {
    live.develop.same_ignoring_analyses(&merged.develop) && split(live).compared == split(merged).compared
}

// ---- replacing a photo in the catalog

impl Catalog {
    /// The op that replaces the photo `merged.id` with `merged`: `RemovePhoto` and `AddPhoto` in one batch. Neither touches
    /// an album's members, its order or its cover, a stack's members or top, a remote link or the previews index, so they
    /// stand as they were (unlike [`Catalog::delete_photos_permanently_ops`], which takes the photo out of all of them
    /// first), and the batch's inverse puts the old record back as it was. `merged` is added as `AddPhoto` adds a record:
    /// its History is cut to the limit.
    pub fn replace_photo_ops(&self, merged: Photo) -> Result<Op, CatalogError> {
        let id = merged.id;
        if !self.photos.contains_key(&id) {
            return Err(CatalogError::NoPhoto(id));
        }
        Ok(Op::Batch { ops: vec![Op::RemovePhoto { id }, Op::AddPhoto { photo: Box::new(merged) }] })
    }
}

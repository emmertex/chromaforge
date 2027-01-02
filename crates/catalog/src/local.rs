//! Evicting untouched Local browse records (catalog-only; never touches disk/XMP).
//! Evicted iff: `Photo::local` file record (not deleted/virtual copy), folder unbrowsed >= `days`
//! (missing timestamp = stamp now, keep), `untouched_local()`, and unreferenced (albums, stacks,
//! virtual copies, or caller `in_use`).
//! Untouched = `local_baseline` matches `fingerprint()` (or legacy: all user fields empty/default,
//! ignoring `nr_outliers`).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::Serialize;

use crate::{Catalog, Op, Photo, PhotoId, Source};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalRecords {
    pub untouched: Vec<PhotoId>,
    pub kept: Vec<(PhotoId, String)>,
}

pub const DEFAULT_FORGET_DAYS: u32 = 30;

/// Max removals per `Op::Batch`.
const BATCH: usize = 2000;

/// Stable 64-bit FNV-1a streaming hasher (unlike `std::hash::Hasher`).
struct Fnv(u64);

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

pub fn folder_of(p: &Photo) -> Option<String> {
    match &p.source {
        // `/` and `\` are both separators across platforms.
        Source::File { path } => {
            let key = crate::query::folder_key(path);
            // Drive/share roots keep trailing `/` (`c:/`, `//srv/share/`).
            key.rsplit_once('/').map(|(dir, _)| if dir.is_empty() { "/".to_string() } else { crate::query::folder_key(&format!("{dir}/")) })
        }
        Source::Demo { .. } => None,
    }
}

impl Photo {
    /// Hash of all fields except `local_baseline`.
    pub fn fingerprint(&self) -> u64 {
        let mut h = Fnv(0xcbf2_9ce4_8422_2325);
        let r = if self.local_baseline.is_some() {
            let mut p = self.clone();
            p.local_baseline = None;
            serde_json::to_writer(&mut h, &p)
        } else {
            serde_json::to_writer(&mut h, self)
        };
        // Serialisation failure -> 0 (won't match baseline -> kept).
        if r.is_err() { 0 } else { h.0 }
    }

    pub fn set_local_baseline(&mut self) {
        self.local_baseline = None;
        self.local_baseline = Some(self.fingerprint());
    }

    /// True if Local record is unchanged since browse (ignores album/stack/copy refs).
    pub fn untouched_local(&self) -> bool {
        if !self.local || self.deleted || self.copy_of.is_some() || self.copy_name.is_some() || folder_of(self).is_none() {
            return false;
        }
        match self.local_baseline {
            Some(b) => self.fingerprint() == b,
            None => self.looks_unedited(),
        }
    }

    /// Legacy check (no baseline): all user fields empty/default; `nr_outliers` ignored (#4391).
    ///
    /// Every field of [`Photo`], [`crate::Meta`] and [`crate::VideoMeta`] is named below, so a field added to any of them
    /// does not compile until it is put in one of two lists: what the user can set (checked), or what the file or the
    /// import sets (ignored, with the reason). An allow-list of "the user fields I remember" is how a later field
    /// (headline, named faces, a video trim) came to be evicted with its edit.
    fn looks_unedited(&self) -> bool {
        // Deferred: `import_defaults()` does camera lookup by name.
        let develop_as_imported = || {
            let mut defaults = self.import_defaults();
            defaults.detail.nr_outliers = self.develop.detail.nr_outliers;
            *self.develop == defaults
        };
        let Photo {
            // what the file and the import give it, or the catalog keeps for its own use (never a user's edit)
            id: _,
            source: _,
            file_name: _,
            kind: _,
            format: _,
            width: _,
            height: _,
            file_size: _,
            captured: _,
            captured_fallback: _,
            imported: _,
            duration: _,
            as_shot_wb: _,
            sensor_noise: _,
            content_hash: _,
            embedded_lens: _,
            sha1: _,
            xmp: _,
            embedded: _,
            rewritten: _,
            preview_only: _,
            preview_checked: _,
            local_baseline: _,
            // the import's: the JPEG twin found beside a raw, the settings an import preset or user default gave it
            // (`develop` is compared with them below)
            companion_jpeg: _,
            import_look: _,
            import_state: _,
            // what `untouched_local` has already ruled out (a deleted record, a virtual copy), or what an empty History
            // makes meaningless
            deleted: _,
            local: _,
            copy_of: _,
            copy_name: _,
            history_cursor: _,
            develop: _,
            // what the user sets
            meta,
            rating,
            flag,
            label,
            edited,
            versions,
            history,
            before,
            exported,
            merge_sources,
            analysis,
            cull_report,
            plugin_fields,
            video,
        } = self;
        let crate::Meta {
            // read from the file at import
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
            focus: _,
            source_colour: _,
            image_number: _,
            mechanical_shutter_count: _,
            camera_notes: _,
            maker_serial: _,
            maker_lens: _,
            // what the user writes (an IPTC field the file already had counts as theirs too: the record is kept)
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
        } = meta;
        // (a video's probe results are the file's; its trim and poster frame are the user's)
        let video_untouched =
            video.as_ref().is_none_or(|v| {
                let crate::VideoMeta {
                    duration: _,
                    fps_num: _,
                    fps_den: _,
                    width: _,
                    height: _,
                    codec: _,
                    has_audio: _,
                    trim_in,
                    trim_out,
                    poster_time,
                } = v;
                *trim_in <= 0.0 && trim_out.is_none() && poster_time.is_none()
            });
        *rating == 0
            && *flag == crate::Flag::None
            && label.is_none()
            && edited.is_none()
            && history.is_empty()
            && versions.is_empty()
            && before.is_none()
            && exported.is_none()
            && merge_sources.is_none()
            && plugin_fields.is_empty()
            && video_untouched
            && develop_as_imported()
            && analysis.is_none()
            && cull_report.is_none()
            && title.is_empty()
            && headline.is_empty()
            && caption.is_empty()
            && description_writer.is_empty()
            && category.is_empty()
            && supplemental_categories.is_empty()
            && subject_code.is_empty()
            && alt_text.is_empty()
            && extended_description.is_empty()
            && keywords.is_empty()
            && creator.is_empty()
            && contact.is_empty()
            && copyright.is_empty()
            && copyright_status.is_unknown()
            && usage_terms.is_empty()
            && copyright_url.is_empty()
            && location.is_empty()
            && city.is_empty()
            && state.is_empty()
            && country.is_empty()
            && country_code.is_empty()
            && gps.is_none()
            && gps_removed.is_none()
            && regions.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgetPlan {
    pub local: usize,
    pub evict: Vec<PhotoId>,
    pub kept_recent: usize,
    pub kept_touched: usize,
    pub kept_in_use: usize,
    pub stamp: Vec<String>,
    pub unstamp: Vec<String>,
    #[serde(skip)]
    pub now: String,
}

impl ForgetPlan {
    pub fn ops(&self) -> Vec<Op> {
        let mut ops: Vec<Op> = self.stamp.iter().map(|f| Op::SetBrowsed { folder: f.clone(), at: Some(self.now.clone()) }).collect();
        ops.extend(self.evict.chunks(BATCH).map(|c| Op::Batch { ops: c.iter().map(|id| Op::RemovePhoto { id: *id }).collect() }));
        ops.extend(self.unstamp.iter().map(|f| Op::SetBrowsed { folder: f.clone(), at: None }));
        ops
    }
}

impl Catalog {
    pub fn last_browsed(&self, folder: &str) -> Option<&str> {
        self.browsed.get(&crate::query::folder_key(folder)).map(String::as_str)
    }

    pub fn browsed_folders(&self) -> &BTreeMap<String, String> {
        &self.browsed
    }

    /// Partition Local (non-deleted) records for `files` into evictable `untouched` vs `kept`.
    pub fn local_records_of(&self, files: &HashSet<String>) -> LocalRecords {
        let mut out = LocalRecords::default();
        if files.is_empty() {
            return out;
        }
        let referenced = self.referenced();
        for p in self.photos.values().filter(|p| p.local && !p.deleted) {
            let Source::File { path } = &p.source else { continue };
            if !files.contains(path) {
                continue;
            }
            if p.untouched_local() && !referenced.contains(&p.id) {
                out.untouched.push(p.id);
            } else {
                out.kept.push((p.id, path.clone()));
            }
        }
        out.untouched.sort_unstable();
        out.kept.sort_unstable();
        out
    }

    /// Plan eviction of untouched Local records unbrowsed >= `days` as of `now` (ISO 8601).
    /// `days == 0` or invalid `now` evicts nothing.
    pub fn forget_local_plan(&self, now: &str, days: u32, in_use: &dyn Fn(&Photo) -> bool) -> ForgetPlan {
        let mut plan = ForgetPlan { now: now.to_string(), ..Default::default() };
        let now_s = crate::stacks::iso_seconds(now);
        let max_age = i64::from(days) * 86_400;
        let referenced = self.referenced();
        let candidates: Vec<&Photo> = self
            .photos
            .values()
            .filter(|p| p.local && !referenced.contains(&p.id))
            .filter(|p| folder_of(p).and_then(|f| self.browsed.get(&f)).is_some_and(|at| is_old(at, now_s, days, max_age)))
            .map(|p| &**p)
            .collect();
        let untouched: HashSet<PhotoId> = untouched_of(&candidates);
        let mut stamp = BTreeSet::new();
        let mut remaining: BTreeSet<String> = BTreeSet::new();
        for p in self.photos.values().filter(|p| p.local) {
            plan.local += 1;
            let Some(folder) = folder_of(p) else {
                plan.kept_in_use += 1;
                continue;
            };
            let recent = match (self.browsed.get(&folder), now_s) {
                // never browsed: stamped with `now`, and kept (with no usable `now` there is no time to stamp: a folder given
                // the invalid text would never become old)
                (None, _) => {
                    if now_s.is_some() {
                        stamp.insert(folder.clone());
                    }
                    true
                }
                (Some(at), _) => !is_old(at, now_s, days, max_age),
            };
            let keep = if recent {
                plan.kept_recent += 1;
                true
            } else if referenced.contains(&p.id) || in_use(p) {
                plan.kept_in_use += 1;
                true
            } else if !untouched.contains(&p.id) {
                plan.kept_touched += 1;
                true
            } else {
                plan.evict.push(p.id);
                false
            };
            if keep {
                remaining.insert(folder);
            }
        }
        plan.stamp = stamp.into_iter().collect();
        plan.unstamp = self.browsed.keys().filter(|f| !remaining.contains(*f)).cloned().collect();
        plan
    }

    pub fn forgettable_local(&self, ids: &[PhotoId]) -> Vec<PhotoId> {
        let referenced = self.referenced();
        let candidates: Vec<&Photo> =
            ids.iter().filter(|id| !referenced.contains(id)).filter_map(|id| self.photos.get(id)).filter(|p| p.local).map(|p| &**p).collect();
        let untouched = untouched_of(&candidates);
        ids.iter().copied().filter(|id| untouched.contains(id)).collect()
    }

    fn referenced(&self) -> HashSet<PhotoId> {
        let mut referenced: HashSet<PhotoId> = HashSet::new();
        for a in self.albums.values() {
            referenced.extend(a.photos.iter().copied());
            referenced.extend(a.cover);
        }
        for s in self.stacks.values() {
            referenced.extend(s.photos.iter().copied());
        }
        referenced.extend(self.photos.values().filter_map(|p| p.copy_of));
        referenced
    }
}

fn is_old(at: &str, now_s: Option<i64>, days: u32, max_age: i64) -> bool {
    days > 0 && matches!((now_s, crate::stacks::iso_seconds(at)), (Some(n), Some(a)) if n - a >= max_age)
}

fn untouched_of(photos: &[&Photo]) -> HashSet<PhotoId> {
    let check = |chunk: &[&Photo]| chunk.iter().filter(|p| p.untouched_local()).map(|p| p.id).collect::<Vec<_>>();
    #[cfg(not(target_arch = "wasm32"))]
    {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        if threads > 1 && photos.len() >= 256 {
            let size = photos.len().div_ceil(threads);
            return std::thread::scope(|sc| {
                let jobs: Vec<_> = photos.chunks(size).map(|c| sc.spawn(move || check(c))).collect();
                // Panicked job -> photos omitted (kept).
                jobs.into_iter().filter_map(|j| j.join().ok()).flatten().collect()
            });
        }
    }
    check(photos).into_iter().collect()
}

impl Op {
    pub fn photo_ids(&self, out: &mut impl FnMut(PhotoId)) {
        match self {
            Op::AddPhoto { photo } => out(photo.id),
            Op::RemovePhoto { id }
            | Op::SetRating { id, .. }
            | Op::SetFlag { id, .. }
            | Op::SetLabel { id, .. }
            | Op::SetDevelop { id, .. }
            | Op::SetMeta { id, .. }
            | Op::SetDeleted { id, .. }
            | Op::SetLocal { id, .. }
            | Op::SetVersions { id, .. }
            | Op::SetHistory { id, .. }
            | Op::PushHistory { id, .. }
            | Op::SetHistoryCursor { id, .. }
            | Op::SetBefore { id, .. }
            | Op::SetExported { id, .. }
            | Op::SetMergeSources { id, .. }
            | Op::SetCompanion { id, .. }
            | Op::SetCaptured { id, .. }
            | Op::SetAnalysis { id, .. }
            | Op::SetCullReport { id, .. }
            | Op::SetFile { id, .. }
            | Op::Relink { id, .. }
            | Op::SetContent { id, .. }
            | Op::SetSha1 { id, .. }
            | Op::SetKind { id, .. }
            | Op::SetXmpStamp { id, .. }
            | Op::SetEmbeddedStamp { id, .. }
            | Op::SetRewritten { id, .. }
            | Op::SetPreview { id, .. }
            | Op::SetEmbeddedLens { id, .. }
            | Op::SetAsShotWb { id, .. }
            | Op::SetSensorNoise { id, .. }
            | Op::SetVideoMeta { id, .. }
            | Op::SetVideoTrim { id, .. }
            | Op::SetVideoPoster { id, .. } => out(*id),
            Op::SetRemote { photo, .. } => out(*photo),
            Op::AddAlbum { album } => {
                album.photos.iter().for_each(|p| out(*p));
                album.cover.into_iter().for_each(&mut *out);
            }
            Op::SetAlbumPhotos { photos, .. } | Op::SetAlbumPhotoOrder { order: photos, .. } | Op::SetStack { photos, .. } => {
                photos.iter().for_each(|p| out(*p))
            }
            Op::SetAlbumCover { cover, .. } => cover.iter().for_each(|p| out(*p)),
            Op::AddStack { stack } => stack.photos.iter().for_each(|p| out(*p)),
            Op::Batch { ops } => ops.iter().for_each(|o| o.photo_ids(out)),
            Op::RemoveAlbum { .. }
            | Op::RenameAlbum { .. }
            | Op::MoveAlbum { .. }
            | Op::SetAlbumOrder { .. }
            | Op::SetAlbumLabel { .. }
            | Op::SetAlbumCreation { .. }
            | Op::SetAlbumRules { .. }
            | Op::RemoveStack { .. }
            | Op::SetLabelName { .. }
            | Op::SetKeyword { .. }
            | Op::SetBrowsed { .. }
            | Op::SetFolderRecord { .. }
            | Op::SetSavedLocation { .. }
            | Op::AddVignettingMap { .. }
            | Op::SetVignettingMapState { .. }
            // (the import journal names photos in its rows, which an undo step never holds)
            | Op::ImportChunk { .. }
            | Op::ImportUnchunk { .. }
            | Op::ImportStatus { .. }
            | Op::ImportDrop { .. } => {}
        }
    }
}

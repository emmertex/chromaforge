//! Read-only importer for LightCraft libraries (`lightcraft-catalog`, v10 and older).
//! Converts `serial` -> `camera_serial`, folds `setImportState` onto photos, and drops unknown
//! mask shapes (or an edit field that is unreadable, each on its own) while preserving rating/flag/label/metadata.
//! Everything it leaves out is counted in [`LegacyReport`].

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::journal::{LOG, SNAPSHOT};
use crate::{Catalog, CatalogError, Op, Photo, PhotoId, Result};

pub const FORMAT: &str = "lightcraft-catalog";
pub const NEWEST: u32 = 10;
const MAX_DEPTH: usize = 64;
const EDIT_FIELDS: [&str; 7] = ["develop", "history", "history_cursor", "versions", "before", "import_state", "import_look"];

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyReport {
    /// Catalog format version (`None` if log-only).
    pub version: Option<u32>,
    pub photos: usize,
    pub replayed: usize,
    /// Log records that failed to parse/apply (whole failed batch counts once here + per-op in `skipped_batch_ops`), a
    /// torn last record, and the record at which a gap in the numbers stopped the replay (the ones after it are in
    /// `records_after_damage`).
    pub skipped_records: usize,
    pub masks_left_out: usize,
    /// Edit fields of photos that this app can't read (one count per field: the current edit, the History, its cursor,
    /// the saved Versions, the import look and state, the Before settings): each is left out and the photo's other edit
    /// fields are kept.
    pub edits_unreadable: usize,
    pub photos_unreadable: usize,
    pub albums_unreadable: usize,
    pub stacks_unreadable: usize,
    pub keywords_unreadable: usize,
    pub folders_unreadable: usize,
    /// Other entries this app can't read: those of its other lists, and each top-level section of the catalog that
    /// this app has no place for (the section is named in the log).
    pub other_unreadable: usize,
    pub skipped_batch_ops: usize,
    /// Records after the first damaged log record, or after the gap in the numbers (replay stops there).
    pub records_after_damage: usize,
    /// Repair lines from `Catalog::repair_structure` (the structure put right, not the History trimmed).
    pub repaired: usize,
}

impl LegacyReport {
    pub fn any_loss(&self) -> bool {
        let clean = LegacyReport { version: self.version, photos: self.photos, replayed: self.replayed, ..Default::default() };
        *self != clean
    }
}

pub fn is_legacy(dir: &Path) -> bool {
    crate::library::foreign_format(dir).as_deref() == Some(FORMAT)
}

/// Read-only load of a LightCraft library folder (or its `catalog.snap`).
pub fn load(path: &Path) -> Result<(Catalog, LegacyReport)> {
    let dir = if path.is_file() { path.parent().unwrap_or(path) } else { path };
    let read = |name: &str| match std::fs::read(dir.join(name)) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(CatalogError::Io(format!("{}: {e}", dir.join(name).display()))),
    };
    let snap = read(SNAPSHOT)?;
    let log = read(LOG)?;
    if snap.is_none() && log.is_none() {
        return Err(CatalogError::Invalid(format!("{} holds no LightCraft library", dir.display())));
    }
    let mut report = LegacyReport::default();
    let (mut cat, seq) = match snap {
        Some(bytes) => {
            let mut v: Value = serde_json::from_slice(&bytes).map_err(|e| CatalogError::Corrupt(format!("{SNAPSHOT}: {e}")))?;
            drop(bytes);
            let format = v.get("format").and_then(Value::as_str).unwrap_or("");
            if format != FORMAT {
                return Err(CatalogError::Foreign(format!("{SNAPSHOT}: format {format:?}, not a LightCraft library")));
            }
            let version = v.get("version").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
            if version > NEWEST {
                return Err(CatalogError::Newer(format!(
                    "this LightCraft library is catalog format v{version}; LightCraft libraries up to v{NEWEST} can be imported"
                )));
            }
            report.version = Some(version);
            let seq = v.get("seq").and_then(Value::as_u64).unwrap_or(0);
            // (taken, not cloned: the catalog can be most of the file, and the snapshot is held as it is)
            let body = v.get_mut("catalog").map(Value::take).unwrap_or(Value::Null);
            (catalog_of(body, &mut report)?, seq)
        }
        None => (Catalog::new(), 0),
    };
    if let Some(log) = log {
        replay(&mut cat, &log, seq, &mut report);
    }
    // (structure only, as the import from this app's own catalogs: the catalog read here keeps all of a photo's History.
    // It is not what the import leaves: the plan adds each new photo with `Op::AddPhoto`, which trims the History to
    // `HISTORY_LIMIT` as it is added)
    let repaired = cat.repair_structure();
    for r in &repaired {
        log::warn!("LightCraft library: {r}");
    }
    report.repaired = repaired.len();
    cat.revision = 0;
    report.photos = cat.photos().count();
    Ok((cat, report))
}

/// The names of the top-level sections this app's [`Catalog`] reads: serde's own list of its fields, so there is no
/// second copy of it here to drift.
fn catalog_sections() -> &'static [&'static str] {
    use serde::de::{self, Deserializer, Visitor};

    /// A deserializer that asks for a struct, notes which fields it has, and fails.
    struct Names<'a>(&'a std::cell::Cell<&'static [&'static str]>);
    impl<'de> Deserializer<'de> for Names<'_> {
        type Error = de::value::Error;
        fn deserialize_any<V: Visitor<'de>>(self, _: V) -> std::result::Result<V::Value, Self::Error> {
            Err(de::Error::custom("only the names are wanted"))
        }
        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            fields: &'static [&'static str],
            _: V,
        ) -> std::result::Result<V::Value, Self::Error> {
            self.0.set(fields);
            Err(de::Error::custom("only the names are wanted"))
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit unit_struct
            newtype_struct seq tuple tuple_struct map enum identifier ignored_any
        }
    }
    let names = std::cell::Cell::new(&[][..]);
    let _ = Catalog::deserialize(Names(&names));
    names.get()
}

/// Whether a value holds nothing that could be lost: null, or a list or map with nothing in it.
fn holds_nothing(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

fn catalog_of(mut body: Value, report: &mut LegacyReport) -> Result<Catalog> {
    let Some(obj) = body.as_object_mut() else {
        return Err(CatalogError::Corrupt(format!("{SNAPSHOT}: no catalog")));
    };
    // a section this app has no place for isn't read at all (the catalog ignores what it doesn't know): each that holds
    // something is counted, and named, rather than dropped without a word
    let known = catalog_sections();
    for (section, value) in obj.iter() {
        if !known.contains(&section.as_str()) && !holds_nothing(value) {
            log::warn!("LightCraft library: the catalog section {section:?} is not one this app reads; it is left out");
            report.other_unreadable += 1;
        }
    }
    if let Some(Value::Object(photos)) = obj.get_mut("photos") {
        photos.retain(|_, p| match photo_value(std::mem::take(p), report) {
            Some(fixed) => {
                *p = fixed;
                true
            }
            None => {
                report.photos_unreadable += 1;
                false
            }
        });
    }
    match Catalog::deserialize(&body) {
        Ok(c) => Ok(c),
        Err(e) => {
            // something in it this app reads differently: each list is read again on its own, and each entry of a
            // list that fails, so what can't be read costs only itself (and is counted in the report)
            log::warn!("LightCraft library: {e}; reading it piece by piece");
            by_piece(body, report)
        }
    }
}

fn counter<'a>(report: &'a mut LegacyReport, section: &str) -> &'a mut usize {
    match section {
        "albums" => &mut report.albums_unreadable,
        "stacks" => &mut report.stacks_unreadable,
        "keyword_list" => &mut report.keywords_unreadable,
        "folder_records" => &mut report.folders_unreadable,
        _ => &mut report.other_unreadable,
    }
}

fn reads_alone(section: &str, value: &Value) -> bool {
    let mut one = serde_json::Map::new();
    for key in ["photos", "albums"] {
        one.insert(key.into(), Value::Object(Default::default()));
    }
    for key in ["next_photo", "next_album"] {
        one.insert(key.into(), Value::from(0));
    }
    one.insert(section.into(), value.clone());
    Catalog::deserialize(Value::Object(one)).is_ok()
}

fn by_piece(body: Value, report: &mut LegacyReport) -> Result<Catalog> {
    let Value::Object(body) = body else { return Err(CatalogError::Corrupt(format!("{SNAPSHOT}: no catalog"))) };
    let mut kept = serde_json::Map::new();
    for key in ["photos", "next_photo", "next_album", "next_stack"] {
        if let Some(v) = body.get(key) {
            kept.insert(key.into(), v.clone());
        }
    }
    kept.entry("next_photo").or_insert(Value::from(0));
    kept.entry("next_album").or_insert(Value::from(0));
    kept.insert("albums".into(), Value::Object(Default::default()));
    for (section, value) in body {
        if matches!(section.as_str(), "photos" | "next_photo" | "next_album" | "next_stack") {
            continue;
        }
        if reads_alone(&section, &value) {
            kept.insert(section, value);
            continue;
        }
        let good = match value {
            Value::Object(items) => {
                let mut good = serde_json::Map::new();
                for (k, v) in items {
                    let one = Value::Object(std::iter::once((k.clone(), v.clone())).collect());
                    if reads_alone(&section, &one) {
                        good.insert(k, v);
                    } else {
                        *counter(report, &section) += 1;
                    }
                }
                Value::Object(good)
            }
            Value::Array(items) => {
                let (good, bad): (Vec<Value>, Vec<Value>) = items.into_iter().partition(|v| reads_alone(&section, &Value::Array(vec![v.clone()])));
                *counter(report, &section) += bad.len();
                Value::Array(good)
            }
            // a list that isn't a list or a map at all: left out whole, counted once
            _ => {
                *counter(report, &section) += 1;
                continue;
            }
        };
        kept.insert(section, good);
    }
    Catalog::deserialize(Value::Object(kept)).map_err(|e| CatalogError::Corrupt(format!("{SNAPSHOT}: {e}")))
}

/// A photo record as this app's: converted, and when something in its edits can't be read, with that field left out and
/// the rest kept (each edit field is tried on its own, and counted in `edits_unreadable` when it goes). `None` when the
/// photo can't be read even without its edits.
fn photo_value(p: Value, report: &mut LegacyReport) -> Option<Value> {
    let mut fixed = p;
    convert(&mut fixed, 0, report);
    if Photo::deserialize(&fixed).is_ok() {
        return Some(fixed);
    }
    // its edits are what this app can't read: it comes in unedited, then each edit field is put back that reads
    let obj = fixed.as_object_mut()?;
    let saved: Vec<(&str, Value)> = EDIT_FIELDS.iter().filter_map(|f| obj.remove(*f).map(|v| (*f, v))).collect();
    let unedited = serde_json::to_value(lcc_develop::DevelopSettings::default()).ok()?;
    obj.insert("develop".into(), unedited.clone());
    Photo::deserialize(&fixed).ok()?;
    for (field, value) in saved {
        let obj = fixed.as_object_mut()?;
        obj.insert(field.into(), value);
        if Photo::deserialize(&fixed).is_err() {
            let obj = fixed.as_object_mut()?;
            // (an unreadable current edit is the default one again, the others are absent)
            if field == "develop" {
                obj.insert(field.into(), unedited.clone());
            } else {
                obj.remove(field);
            }
            report.edits_unreadable += 1;
        }
    }
    Some(fixed)
}

/// Turn LightCraft's record shapes into this app's, in place: the serial number's name, and masks this app can't
/// read left out.
fn convert(v: &mut Value, depth: usize, report: &mut LegacyReport) {
    if depth > MAX_DEPTH {
        return;
    }
    match v {
        Value::Object(o) => {
            // a photo's metadata: `serial` beside `camera`
            if o.contains_key("camera")
                && !o.contains_key("camera_serial")
                && let Some(serial) = o.remove("serial")
            {
                o.insert("camera_serial".into(), serial);
            }
            if let Some(Value::Array(masks)) = o.get_mut("masks") {
                let before = masks.len();
                masks.retain(|m| m.get("components").is_none() || serde_json::from_value::<lcc_develop::Mask>(m.clone()).is_ok());
                report.masks_left_out += before - masks.len();
            }
            for x in o.values_mut() {
                convert(x, depth + 1, report);
            }
        }
        Value::Array(a) => {
            for x in a {
                convert(x, depth + 1, report);
            }
        }
        _ => {}
    }
}

/// Apply the log's records after the snapshot (`seq`) in order: the first must be the next number after it, then each
/// the next after the one before. A damaged record, or a number that isn't the next (a record is missing), ends the
/// replay there and is counted; a number already used is skipped. This is how this app's own `Journal` follows its log
/// (LightCraft's, the app this one was forked from, is read as that one is: the repository holds no real LightCraft log
/// to check the numbering against).
fn replay(cat: &mut Catalog, log: &[u8], seq: u64, report: &mut LegacyReport) {
    let lines: Vec<&[u8]> = log.split(|b| *b == b'\n').filter(|l| !l.iter().all(u8::is_ascii_whitespace)).collect();
    let last = lines.len().saturating_sub(1);
    // the number the next record must have: the one after the snapshot's, then each after the one applied
    let mut next = seq.saturating_add(1);
    for (i, line) in lines.into_iter().enumerate() {
        let Some((s, op)) = std::str::from_utf8(line).ok().and_then(|l| record(l.trim_end_matches('\r'))) else {
            // a torn last record is dropped; damage earlier stops the replay
            report.skipped_records += 1;
            if i < last {
                report.records_after_damage += last - i;
                break;
            }
            continue;
        };
        if s < next {
            // already in the snapshot
            continue;
        }
        if s != next {
            // a record is missing (the log was cut, or belongs to another snapshot): what follows would be applied to a
            // state that lacks it, so the replay stops here as it does at a damaged record, and says so
            report.skipped_records += 1;
            report.records_after_damage += last - i;
            break;
        }
        next = next.saturating_add(1);
        let mut op = op;
        convert(&mut op, 0, report);
        if apply(cat, op, 0, report) {
            report.replayed += 1;
        } else {
            report.skipped_records += 1;
        }
    }
}

/// One log line `{"seq":N,"crc":C,"op":{…}}` whose CRC matches: (seq, op).
fn record(line: &str) -> Option<(u64, Value)> {
    let rest = line.strip_prefix("{\"seq\":")?;
    let (seq, rest) = rest.split_once(",\"crc\":")?;
    let (crc, rest) = rest.split_once(",\"op\":")?;
    let body = rest.strip_suffix('}')?;
    let (seq, crc) = (seq.parse::<u64>().ok()?, crc.parse::<u32>().ok()?);
    if crc32fast::hash(body.as_bytes()) != crc {
        return None;
    }
    Some((seq, serde_json::from_str(body).ok()?))
}

/// Apply one converted LightCraft op. → whether it took.
fn apply(cat: &mut Catalog, mut op: Value, depth: usize, report: &mut LegacyReport) -> bool {
    let kind = op.get("op").and_then(Value::as_str).map(str::to_owned);
    match kind.as_deref() {
        Some("setImportState") => {
            let Some(id) = op.get("id").and_then(Value::as_u64) else { return false };
            let state = match op.get("state") {
                None | Some(Value::Null) => None,
                Some(s) => match serde_json::from_value::<lcc_develop::DevelopSettings>(s.clone()) {
                    Ok(s) => Some(Arc::new(s)),
                    Err(_) => return false,
                },
            };
            cat.photo_mut(PhotoId(id)).map(|p| p.import_state = state).is_ok()
        }
        Some("batch") if depth < MAX_DEPTH => {
            let ops = op.get("ops").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut any = false;
            for o in ops {
                if apply(cat, o, depth + 1, report) {
                    any = true;
                } else {
                    report.skipped_batch_ops += 1;
                }
            }
            any
        }
        Some("addPhoto") => {
            let Some(p) = op.get_mut("photo").map(Value::take) else { return false };
            let Some(photo) = photo_value(p, report).and_then(|v| serde_json::from_value::<Photo>(v).ok()) else { return false };
            cat.apply(Op::AddPhoto { photo: Box::new(photo) }).is_ok()
        }
        _ => serde_json::from_value::<Op>(op).ok().is_some_and(|op| cat.apply(op).is_ok()),
    }
}

#[cfg(test)]
mod tests {
    //! Import LightCraft Library (test notes 2026-11-05, 19:33): a LightCraft library (`lightcraft-catalog` v10) is read
    //! with its edits, masks, picks and collections, converted to this app's records, and never changed. The records
    //! below are what LightCraft itself writes (made by its own catalog code for this test, a synthetic library).

    use std::path::{Path, PathBuf};

    use serde_json::{Value, json};

    use super::{self as lightcraft, LegacyReport};
    use crate::{ColorLabel, Flag, PhotoId, transfer};

    /// A photo's develop settings as LightCraft writes them: exposure 0.7 and three masks (a radial gradient, a
    /// remembered "Wedding dress" with its segmentation, the subject), the dress linked across photos.
    const FORK_DEVELOP: &str = r#"{"version":1,"process":3,"profile":{"id":"lc.color","amount":100.0},"treatment":"color","wb":{"mode":"asShot","temp":6500.0,"tint":0.0},"light":{"exposure":0.7,"contrast":0.0,"highlights":0.0,"shadows":0.0,"whites":0.0,"blacks":0.0},"curve":{"highlights":0.0,"lights":0.0,"darks":0.0,"shadows":0.0,"split_shadows":25.0,"split_mid":50.0,"split_highlights":75.0,"master":[],"red":[],"green":[],"blue":[],"refine_saturation":100.0},"color":{"vibrance":0.0,"saturation":0.0},"mixer":{"red":{"hue":0.0,"sat":0.0,"lum":0.0},"orange":{"hue":0.0,"sat":0.0,"lum":0.0},"yellow":{"hue":0.0,"sat":0.0,"lum":0.0},"green":{"hue":0.0,"sat":0.0,"lum":0.0},"aqua":{"hue":0.0,"sat":0.0,"lum":0.0},"blue":{"hue":0.0,"sat":0.0,"lum":0.0},"purple":{"hue":0.0,"sat":0.0,"lum":0.0},"magenta":{"hue":0.0,"sat":0.0,"lum":0.0}},"point_colors":[],"bw_mix":{"red":0.0,"orange":0.0,"yellow":0.0,"green":0.0,"aqua":0.0,"blue":0.0,"purple":0.0,"magenta":0.0},"grading":{"shadows":{"hue":0.0,"sat":0.0,"lum":0.0},"midtones":{"hue":0.0,"sat":0.0,"lum":0.0},"highlights":{"hue":0.0,"sat":0.0,"lum":0.0},"global":{"hue":0.0,"sat":0.0,"lum":0.0},"blending":50.0,"balance":0.0},"effects":{"texture":0.0,"clarity":0.0,"dehaze":0.0},"vignette":{"amount":0.0,"midpoint":50.0,"roundness":0.0,"feather":50.0,"highlights":0.0,"style":"highlightPriority"},"grain":{"amount":0.0,"size":25.0,"roughness":50.0,"seed":0,"color":0.0,"size_variation":40.0,"clumping":30.0},"detail":{"sharpen_amount":0.0,"sharpen_radius":1.0,"sharpen_detail":25.0,"sharpen_masking":0.0,"nr_luminance":0.0,"nr_detail":50.0,"nr_contrast":0.0,"nr_color":0.0,"nr_color_detail":50.0,"nr_color_smoothness":50.0},"optics":{"remove_ca":false,"lens_profile":false,"profile_distortion":100.0,"profile_vignetting":100.0,"defringe_purple_amount":0.0,"defringe_purple_hue_lo":30.0,"defringe_purple_hue_hi":70.0,"defringe_green_amount":0.0,"defringe_green_hue_lo":40.0,"defringe_green_hue_hi":60.0,"distortion":0.0,"vignetting":0.0,"vignetting_midpoint":50.0,"ca_red":0.0,"ca_blue":0.0},"geometry":{"upright":"off","guides":[],"upright_transform":null,"vertical":0.0,"horizontal":0.0,"rotate":0.0,"aspect":0.0,"scale":100.0,"offset_x":0.0,"offset_y":0.0,"constrain_crop":false},"crop":{"geometry":{"rect":{"x0":0.0,"y0":0.0,"x1":1.0,"y1":1.0},"angle":0.0},"aspect":null,"flip_h":false,"flip_v":false},"orientation":"Normal","masks":[{"id":1,"name":"Glow","visible":true,"invert":false,"components":[{"op":"add","invert":false,"shape":{"kind":"radial","center":{"x":0.5,"y":0.4},"rx":0.2,"ry":0.1,"angle":0.0,"feather":50.0,"invert":false}}],"adjust":{"temp":0.0,"tint":0.0,"exposure":0.5,"contrast":0.0,"highlights":0.0,"shadows":0.0,"whites":0.0,"blacks":0.0,"texture":0.0,"clarity":0.0,"dehaze":0.0,"hue":0.0,"saturation":0.0,"sharpness":0.0,"noise":0.0,"moire":0.0,"defringe":0.0,"color_hue":0.0,"color_sat":0.0,"amount":100.0}},{"id":2,"name":"Dress","visible":true,"invert":false,"components":[{"op":"add","invert":false,"shape":{"kind":"concept","name":"Wedding dress","seg":{"side":4,"data":"k5BABQA="}}}],"adjust":{"temp":0.0,"tint":0.0,"exposure":-0.3,"contrast":0.0,"highlights":0.0,"shadows":0.0,"whites":0.0,"blacks":0.0,"texture":0.0,"clarity":0.0,"dehaze":0.0,"hue":0.0,"saturation":0.0,"sharpness":0.0,"noise":0.0,"moire":0.0,"defringe":0.0,"color_hue":0.0,"color_sat":0.0,"amount":100.0},"link":"L1"},{"id":3,"name":"Couple","visible":true,"invert":false,"components":[{"op":"add","invert":false,"shape":{"kind":"subject","seg":{"side":4,"data":"k5BABQA="}}}],"adjust":{"temp":0.0,"tint":0.0,"exposure":0.0,"contrast":10.0,"highlights":0.0,"shadows":0.0,"whites":0.0,"blacks":0.0,"texture":0.0,"clarity":0.0,"dehaze":0.0,"hue":0.0,"saturation":0.0,"sharpness":0.0,"noise":0.0,"moire":0.0,"defringe":0.0,"color_hue":0.0,"color_sat":0.0,"amount":100.0}}],"spots":[],"red_eye":[],"lens_blur":{"enabled":false,"amount":0.0,"focal_distance":0.0,"focal_range":0.0},"enhance":{"denoise":0.0,"raw_details":false,"super_resolution":false},"calibration":{"shadows_tint":0.0,"red_hue":0.0,"red_sat":0.0,"green_hue":0.0,"green_sat":0.0,"blue_hue":0.0,"blue_sat":0.0},"disabled_sections":[]}"#;
    /// The first photo's record (without its settings), as LightCraft writes it: the serial number is `serial`.
    const FORK_PHOTO: &str = r#"{"id":1,"source":{"type":"file","path":"D:/Shoots/Event/wedding-0001.cr3"},"file_name":"wedding-0001.cr3","kind":"image","format":"CR3","width":6000,"height":4000,"file_size":0,"captured":null,"imported":"2026-10-03T10:00:00Z","meta":{"camera":"Canon EOS R5","serial":"012345678901","lens":"RF24-70mm F2.8 L IS USM","focal_mm":null,"aperture":null,"shutter":"","iso":800,"lens_range":[24.0,70.0],"location":"","city":"","state":"","country":"","gps":null,"title":"","caption":"","alt_text":"","extended_description":"","copyright":"","creator":"","keywords":[]},"rating":4,"flag":"pick","label":null,"edited":"2026-10-04T09:00:00Z","versions":[],"history":[],"deleted":false,"duration":null,"as_shot_wb":null}"#;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lcc-lightcraft-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// `catalog.snap` as LightCraft writes it: the format first (what a quick look at its start reads).
    fn snapshot(version: u32, catalog: &Value) -> String {
        format!("{{\"format\":\"lightcraft-catalog\",\"version\":{version},\"seq\":6,\"catalog\":{catalog}}}\n")
    }

    /// One log line as LightCraft writes it.
    fn record(seq: u64, op: &Value) -> String {
        let body = op.to_string();
        format!("{{\"seq\":{seq},\"crc\":{},\"op\":{body}}}\n", crc32fast::hash(body.as_bytes()))
    }

    fn develop() -> Value {
        serde_json::from_str(FORK_DEVELOP).unwrap()
    }

    /// A LightCraft library: two photos (the first picked, 4 stars, edited with masks) and a collection in the snapshot
    /// (`version`); after it, in the log, the second photo rejected, edited, given its import state and a red label.
    fn write_library(dir: &Path, version: u32) {
        let mut p1: Value = serde_json::from_str(FORK_PHOTO).unwrap();
        p1["develop"] = develop();
        let mut p2 = p1.clone();
        p2["id"] = json!(2);
        p2["file_name"] = json!("wedding-0002.cr3");
        p2["source"]["path"] = json!("D:/Shoots/Event/wedding-0002.cr3");
        p2["rating"] = json!(0);
        p2["flag"] = json!("none");
        p2["edited"] = Value::Null;
        p2["develop"]["light"]["exposure"] = json!(0.0);
        p2["develop"]["masks"] = json!([]);
        let catalog = json!({
            "photos": {"1": p1, "2": p2},
            "albums": {"1": {"id": 1, "name": "Ceremony", "parent": null, "folder": false, "photos": [1, 2], "cover": null}},
            "next_photo": 3, "next_album": 2, "next_stack": 1
        });
        std::fs::write(dir.join("catalog.snap"), snapshot(version, &catalog)).unwrap();
        let mut edited = develop();
        edited["light"]["exposure"] = json!(1.1);
        let mut state = develop();
        state["light"]["exposure"] = json!(0.0);
        state["masks"] = json!([]);
        let log = [
            // already in the snapshot: skipped
            record(6, &json!({"op": "setRating", "id": 1, "rating": 1})),
            record(7, &json!({"op": "setFlag", "id": 2, "flag": "reject"})),
            record(8, &json!({"op": "setDevelop", "id": 2, "settings": edited, "label": "Exposure", "edited": "2026-10-04T09:05:00Z"})),
            record(9, &json!({"op": "setImportState", "id": 2, "state": state})),
            record(10, &json!({"op": "setLabel", "id": 2, "label": "red"})),
        ]
        .concat();
        std::fs::write(dir.join("catalog.log"), log).unwrap();
        std::fs::write(dir.join("catalog.lock"), b"held by LightCraft").unwrap();
    }

    /// Every file in `dir`, with its bytes.
    fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| (e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_lightcraft_library_comes_in_with_its_edits_masks_and_picks_and_is_never_changed() {
        let dir = temp("read");
        write_library(&dir, 10);
        let before = files(&dir);
        assert!(lightcraft::is_legacy(&dir));
        let (cat, report) = lightcraft::load(&dir).unwrap();
        assert_eq!(report, LegacyReport { version: Some(10), photos: 2, replayed: 4, ..Default::default() }, "every record read, none left out");

        let p1 = cat.photo(PhotoId(1)).unwrap();
        assert_eq!((p1.flag, p1.rating), (Flag::Pick, 4), "the pick and the stars (the stale log record skipped)");
        assert_eq!(p1.develop.light.exposure, 0.7);
        assert_eq!(p1.develop.masks.len(), 3, "every mask: gradient, remembered object, subject");
        assert_eq!(p1.develop.masks[1].name, "Dress");
        assert_eq!(p1.develop.masks[1].link, "L1", "linked masks stay linked");
        assert!(
            matches!(&p1.develop.masks[1].components[0].shape, lcc_develop::MaskShape::Concept { name, seg: Some(_) } if name == "Wedding dress"),
            "the remembered object keeps its segmentation: {:?}",
            p1.develop.masks[1].components[0].shape
        );
        assert_eq!(p1.develop.masks[1].adjust.exposure, -0.3);
        assert_eq!(p1.meta.camera_serial, "012345678901", "LightCraft's `serial`");
        assert_eq!(p1.meta.lens_range, Some((24.0, 70.0)));
        assert_eq!(p1.edited.as_deref(), Some("2026-10-04T09:00:00Z"));

        let p2 = cat.photo(PhotoId(2)).unwrap();
        assert_eq!(p2.flag, Flag::Reject, "the reject from the log");
        assert_eq!(p2.label, Some(ColorLabel::Red));
        assert_eq!(p2.develop.light.exposure, 1.1, "the edit from the log");
        assert!(p2.import_state.as_ref().is_some_and(|s| s.light.exposure == 0.0), "the import state from the log");

        let album = cat.albums().find(|a| a.name == "Ceremony").expect("the collection");
        assert_eq!(album.photos, vec![PhotoId(1), PhotoId(2)]);

        // Import from Another Catalog takes it the same way, and the library is exactly as it was
        let other = transfer::load_readonly(&dir).unwrap();
        assert_eq!(other.photos().count(), 2);
        let mut here = crate::Catalog::new();
        let plan = transfer::plan_import(&here, &other);
        assert_eq!(plan.new_photos.len(), 2);
        let op = plan.ops(&mut here, &other, transfer::ConflictRule::Keep);
        here.apply(op).unwrap();
        let mine = here.photos().find(|p| p.file_name == "wedding-0001.cr3").unwrap();
        assert_eq!((mine.flag, mine.develop.masks.len()), (Flag::Pick, 3), "merged with its pick and masks");
        assert_eq!(files(&dir), before, "nothing in the LightCraft library changed, nothing added");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_newer_lightcraft_library_is_refused_and_left_alone() {
        let dir = temp("newer");
        write_library(&dir, lightcraft::NEWEST + 1);
        let before = files(&dir);
        let e = lightcraft::load(&dir).unwrap_err();
        assert!(matches!(e, crate::CatalogError::Newer(_)), "{e}");
        assert_eq!(files(&dir), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A mask this app can't read is left out, the photo's other edits kept; a photo whose settings can't be read at all
    /// comes in unedited with its pick; a damaged record mid-log ends the replay, as LightCraft does.
    #[test]
    fn what_cant_be_read_costs_only_itself() {
        let dir = temp("partial");
        write_library(&dir, 10);
        let mut snap: Value = serde_json::from_slice(&std::fs::read(dir.join("catalog.snap")).unwrap()).unwrap();
        let photos = &mut snap["catalog"]["photos"];
        photos["1"]["develop"]["masks"][0]["components"][0]["shape"] = json!({"kind": "hologram", "depth": 3});
        photos["2"]["develop"]["light"] = json!("not settings");
        photos["2"]["flag"] = json!("pick");
        std::fs::write(dir.join("catalog.snap"), snapshot(10, &snap["catalog"])).unwrap();
        let mut log = std::fs::read_to_string(dir.join("catalog.log")).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        // the third record damaged: it and every one after it are not applied
        log = format!("{}\n{}\n{}x\n{}\n{}\n", lines[0], lines[1], lines[2], lines[3], lines[4]);
        std::fs::write(dir.join("catalog.log"), log).unwrap();

        let (cat, report) = lightcraft::load(&dir).unwrap();
        assert_eq!(report.masks_left_out, 1, "{report:?}");
        assert_eq!(report.edits_unreadable, 1, "{report:?}");
        assert_eq!(report.photos, 2);
        let p1 = cat.photo(PhotoId(1)).unwrap();
        assert_eq!((p1.develop.masks.len(), p1.develop.light.exposure), (2, 0.7), "the other masks and edits kept");
        let p2 = cat.photo(PhotoId(2)).unwrap();
        assert_eq!(p2.develop.light.exposure, 0.0, "unedited");
        assert_eq!(p2.flag, Flag::Reject, "its pick came in, then the log's reject (record 7, before the damage)");
        assert_eq!(p2.label, None, "after the damage: not applied");
        assert_eq!(report.replayed, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// This app's own catalogs and other folders aren't taken for LightCraft libraries; one without a snapshot or log
    /// is refused.
    #[test]
    fn only_a_lightcraft_library_is_read_as_one() {
        let dir = temp("other");
        std::fs::write(dir.join("catalog.snap"), br#"{"format":"lcc-catalog","version":16,"seq":0,"catalog":{}}"#).unwrap();
        assert!(!lightcraft::is_legacy(&dir));
        assert!(matches!(lightcraft::load(&dir), Err(crate::CatalogError::Foreign(_))));
        let empty = temp("empty");
        assert!(!lightcraft::is_legacy(&empty));
        assert!(lightcraft::load(&empty).is_err());
        std::fs::write(dir.join("catalog.snap"), b"{\"format\":\"lightcraft-catalog\",\"version\":10,\"seq\":0,\"catalog\":42}").unwrap();
        assert!(lightcraft::load(&dir).is_err(), "a snapshot without a catalog");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty);
    }

    /// A LightCraft library made from this app's own catalog (its records are the same shape): two photos, two
    /// collections (one smart), a stack, a listed keyword, a folder record, a label name and a saved location. `edit`
    /// changes the snapshot's catalog JSON before it is written.
    fn write_rich_library(dir: &Path, edit: impl FnOnce(&mut Value)) {
        use crate::{Album, AlbumId, Catalog, Filter, Op, Photo, Source, Stack};
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for i in 0..3 {
            let id = c.alloc_photo_id();
            let p = Photo::new(id, Source::File { path: format!("D:/Shoots/{i}.jpg") }, &format!("{i}.jpg"), "JPEG", 60, 40, "2026-10-03T10:00:00Z");
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        let (a, b) = (c.alloc_album_id(), c.alloc_album_id());
        c.apply(Op::AddAlbum { album: Album { photos: ids.clone(), ..Album::new(a, "Ceremony") } }).unwrap();
        c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(Filter { rating: 3, ..Default::default() })), ..Album::new(b, "Smart") } })
            .unwrap();
        let s = c.alloc_stack_id();
        c.apply(Op::AddStack { stack: Stack { id: s, photos: vec![ids[0], ids[1]], collapsed: false } }).unwrap();
        c.apply(Op::SetKeyword { path: "Travel|Italy".into(), info: Some(Default::default()) }).unwrap();
        c.apply(c.folder_label_op("D:/Shoots", Some(ColorLabel::Red))).unwrap();
        let _ = AlbumId(0);
        let mut catalog: Value = serde_json::from_str(&c.to_snapshot()).unwrap();
        edit(&mut catalog);
        std::fs::write(dir.join("catalog.snap"), snapshot(10, &catalog)).unwrap();
    }

    /// One smart collection with a filter field this app lacks used to make the whole catalog unreadable, and the import
    /// kept the photos only: every collection, stack, keyword and folder record was gone, and nothing said so. Each
    /// entry is read on its own now, and the ones that can't be are counted.
    #[test]
    fn one_unreadable_collection_costs_only_itself_and_is_counted() {
        let dir = temp("piece");
        write_rich_library(&dir, |c| {
            c["albums"]["9"] = json!({"id": 9, "name": "Odd", "parent": null, "folder": false, "photos": [], "cover": null,
                                      "smart": {"rating": 3, "aFieldThisBuildLacks": true}});
            c["next_album"] = json!(10);
        });
        let (cat, report) = lightcraft::load(&dir).unwrap();
        assert_eq!(cat.photos().count(), 3);
        let names: Vec<String> = cat.albums().map(|a| a.name.clone()).collect();
        assert_eq!(names, ["Ceremony", "Smart"], "the readable collections come in");
        assert_eq!(cat.stacks().count(), 1, "the stack comes in");
        assert!(cat.keyword_info("travel|italy").is_some(), "the keyword list comes in");
        assert_eq!(cat.folder_record("D:/Shoots").map(|r| r.label), Some(Some(ColorLabel::Red)), "the folder record comes in");
        assert_eq!(report.albums_unreadable, 1, "{report:?}");
        assert!(report.any_loss());
        assert_eq!(
            (report.stacks_unreadable, report.keywords_unreadable, report.folders_unreadable, report.other_unreadable),
            (0, 0, 0, 0),
            "{report:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every list is read on its own and each entry of it: the unreadable entries are counted by what they are.
    #[test]
    fn every_kind_of_unreadable_entry_is_counted_and_the_rest_comes_in() {
        let dir = temp("kinds");
        write_rich_library(&dir, |c| {
            c["stacks"]["7"] = json!({"id": "seven", "photos": []});
            c["keyword_list"]["bad"] = json!({"path": 5});
            c["folder_records"]["D:/Bad"] = json!({"label": "ultraviolet"});
            c["label_names"]["red"] = json!(12);
            c["saved_locations"]["x"] = json!("not a location");
            // an album whose folder is the unreadable one comes in at the top level (repaired, and said so)
            c["albums"]["8"] = json!({"id": 8, "name": 5, "folder": true});
            c["albums"]["9"] = json!({"id": 9, "name": "Inside", "parent": 8, "folder": false, "photos": [1], "cover": null});
            c["next_album"] = json!(10);
        });
        let (cat, report) = lightcraft::load(&dir).unwrap();
        assert_eq!(cat.stacks().count(), 1);
        assert!(cat.keyword_info("travel|italy").is_some());
        assert!(cat.folder_record("D:/Shoots").is_some());
        assert_eq!(cat.albums().find(|a| a.name == "Inside").map(|a| a.parent), Some(None), "moved to the top level");
        assert_eq!(report.stacks_unreadable, 1, "{report:?}");
        assert_eq!(report.keywords_unreadable, 1, "{report:?}");
        assert_eq!(report.folders_unreadable, 1, "{report:?}");
        assert_eq!(report.other_unreadable, 2, "{report:?}");
        assert_eq!(report.albums_unreadable, 1, "{report:?}");
        assert_eq!(report.repaired, 1, "{report:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A batch in the log whose ops partly fail, and records after a damaged one, are counted.
    #[test]
    fn log_records_that_do_not_apply_are_counted() {
        let dir = temp("log");
        write_rich_library(&dir, |_| {});
        let log = [
            record(7, &json!({"op": "batch", "ops": [{"op": "setRating", "id": 1, "rating": 2}, {"op": "setRating", "id": 99, "rating": 2}]})),
            record(8, &json!({"op": "setRating", "id": 2, "rating": 1})),
        ]
        .concat();
        std::fs::write(
            dir.join("catalog.log"),
            format!(
                "{log}garbage\n{}{}",
                record(10, &json!({"op": "setRating", "id": 3, "rating": 1})),
                record(11, &json!({"op": "setRating", "id": 3, "rating": 2}))
            ),
        )
        .unwrap();
        let (cat, report) = lightcraft::load(&dir).unwrap();
        assert_eq!(cat.photo(PhotoId(1)).unwrap().rating, 2, "the part of the batch that applied");
        assert_eq!(report.skipped_batch_ops, 1, "{report:?}");
        assert_eq!(report.replayed, 2, "{report:?}");
        assert_eq!(report.records_after_damage, 2, "{report:?}");
        assert_eq!(cat.photo(PhotoId(3)).unwrap().rating, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The report goes along with the catalog to the plan, for whoever shows it.
    #[test]
    fn the_import_plan_carries_what_reading_left_out() {
        let dir = temp("plan");
        write_rich_library(&dir, |c| {
            c["albums"]["9"] = json!({"id": 9, "name": "Odd", "smart": {"aFieldThisBuildLacks": true}});
            c["next_album"] = json!(10);
        });
        let (other, report) = transfer::load_readonly_with_report(&dir).unwrap();
        let plan = transfer::plan_import(&crate::Catalog::new(), &other).with_read_report(report);
        assert_eq!(plan.read.legacy.as_ref().map(|r| r.albums_unreadable), Some(1));
        assert!(plan.read.any_loss());
        assert_eq!(plan.new_albums.len(), 2);
        // a catalog of this app's own kind has no such report
        let own = temp("own");
        let entry = crate::library::create(&own, "c").unwrap();
        assert_eq!(transfer::load_readonly_with_report(&entry).unwrap().1, transfer::ReadReport::default());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&own);
    }

    /// What counts as a loss is everything but the plain facts of a clean read: a library that was only put right
    /// (`repaired`) is not clean either.
    #[test]
    fn a_library_that_was_only_repaired_is_not_a_clean_read() {
        let clean = LegacyReport { version: Some(10), photos: 3, replayed: 2, ..Default::default() };
        assert!(!clean.any_loss(), "the plain facts of a read are no loss");
        assert!(LegacyReport { repaired: 1, ..clean.clone() }.any_loss());
        assert!(LegacyReport { skipped_records: 1, ..clean.clone() }.any_loss());
        assert!(LegacyReport { other_unreadable: 1, ..clean }.any_loss());
    }

    /// A list written as an array (the links to remote services) is read entry by entry too.
    #[test]
    fn an_unreadable_entry_of_a_list_costs_only_itself() {
        let dir = temp("array");
        write_rich_library(&dir, |c| {
            c["remote"] = json!([
                {"photoId": 1, "service": "immich", "accountId": "a", "remoteId": "x"},
                "garbage",
                {"photoId": "not a photo"},
            ]);
        });
        let (cat, report) = lightcraft::load(&dir).unwrap();
        assert_eq!(cat.remote_of(PhotoId(1)).count(), 1, "the readable link comes in");
        assert_eq!(report.other_unreadable, 2, "{report:?}");
        assert_eq!(cat.photos().count(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One unreadable edit field costs that field only: a History step this app can't read loses the History, and the
    /// current edit and the saved Versions come in; each field that went is counted.
    #[test]
    fn an_unreadable_edit_field_costs_only_that_field() {
        let dir = temp("fields");
        write_library(&dir, 10);
        let mut snap: Value = serde_json::from_slice(&std::fs::read(dir.join("catalog.snap")).unwrap()).unwrap();
        let p1 = &mut snap["catalog"]["photos"]["1"];
        p1["history"] = json!([{"label": "Exposure", "settings": "not settings"}]);
        p1["versions"] = json!([{"name": "Keeper", "created": "2026-10-04T09:00:00Z", "settings": develop()}]);
        // a second field gone on another photo: its Before settings
        let p2 = &mut snap["catalog"]["photos"]["2"];
        p2["before"] = json!({"light": 7});
        std::fs::write(dir.join("catalog.snap"), snapshot(10, &snap["catalog"])).unwrap();
        let (cat, report) = lightcraft::load(&dir).unwrap();
        let p1 = cat.photo(PhotoId(1)).unwrap();
        assert_eq!(p1.develop.light.exposure, 0.7, "the current edit kept");
        assert!(p1.history.is_empty(), "the History that can't be read is left out");
        assert_eq!(p1.versions.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["Keeper"], "the saved Version kept");
        assert!(cat.photo(PhotoId(2)).unwrap().before.is_none());
        assert_eq!(report.edits_unreadable, 2, "one for each field that went: {report:?}");
        assert!(report.any_loss());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The log is followed as it was written: the first record after the snapshot is the next number, then each the
    /// next. A record that is missing stops the replay there (what follows would be applied to a state without it) and
    /// is counted; a repeated number is skipped.
    #[test]
    fn a_log_that_skips_a_record_stops_there_and_says_so() {
        let rating = |seq: u64, id: u64, r: u64| record(seq, &json!({"op": "setRating", "id": id, "rating": r}));
        // snapshot at 6: (log, replayed, ratings of photos 1 and 2, skipped, after damage)
        let cases: [(&str, Vec<String>, usize, (u8, u8), usize, usize); 6] = [
            ("in order", vec![rating(7, 1, 2), rating(8, 2, 3)], 2, (2, 3), 0, 0),
            ("a repeated number", vec![rating(7, 1, 2), rating(7, 2, 5), rating(8, 2, 3)], 2, (2, 3), 0, 0),
            ("the first one skips", vec![rating(8, 1, 2), rating(9, 2, 3)], 0, (4, 0), 1, 1),
            ("one in the middle skips", vec![rating(7, 1, 2), rating(9, 2, 3), rating(10, 1, 5)], 1, (2, 0), 1, 1),
            ("the one just before the next", vec![rating(6, 1, 1), rating(7, 1, 2)], 1, (2, 0), 0, 0),
            ("all already in the snapshot", vec![rating(5, 1, 1), rating(6, 2, 1)], 0, (4, 0), 0, 0),
        ];
        for (what, log, replayed, (r1, r2), skipped, after) in cases {
            let dir = temp("continuity");
            write_library(&dir, 10);
            std::fs::write(dir.join("catalog.log"), log.concat()).unwrap();
            let (cat, report) = lightcraft::load(&dir).unwrap();
            let ratings = (cat.photo(PhotoId(1)).unwrap().rating, cat.photo(PhotoId(2)).unwrap().rating);
            assert_eq!(
                (report.replayed, ratings, report.skipped_records, report.records_after_damage),
                (replayed, (r1, r2), skipped, after),
                "{what}: {report:?}"
            );
            assert_eq!(report.any_loss(), skipped > 0, "{what}");
            let _ = std::fs::remove_dir_all(&dir);
        }
        // a log without a snapshot starts at record 1
        let dir = temp("continuity-log-only");
        write_library(&dir, 10);
        std::fs::remove_file(dir.join("catalog.snap")).unwrap();
        std::fs::write(dir.join("catalog.log"), [rating(2, 1, 2)].concat()).unwrap();
        let (_, report) = lightcraft::load(&dir).unwrap();
        assert_eq!((report.replayed, report.skipped_records), (0, 1), "{report:?}");
        assert!(report.any_loss(), "a log that doesn't start at the beginning is not a clean read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reading a LightCraft library doesn't trim a photo's History to the limit this app keeps while editing: the catalog
    /// `load` returns holds all of it, as the one read from this app's own catalogs does. (What the import leaves in the
    /// library is not this: the plan adds each photo with `Op::AddPhoto`, which trims, and nothing counts the cut.)
    #[test]
    fn reading_a_lightcraft_library_does_not_trim_a_long_history() {
        let dir = temp("history");
        write_library(&dir, 10);
        let mut snap: Value = serde_json::from_slice(&std::fs::read(dir.join("catalog.snap")).unwrap()).unwrap();
        let steps: Vec<Value> = (0..250).map(|i| json!({"label": format!("step {i}"), "settings": develop()})).collect();
        snap["catalog"]["photos"]["1"]["history"] = json!(steps);
        std::fs::write(dir.join("catalog.snap"), snapshot(10, &snap["catalog"])).unwrap();
        let (cat, report) = lightcraft::load(&dir).unwrap();
        assert_eq!(cat.photo(PhotoId(1)).unwrap().history.len(), 250, "{report:?}");
        assert_eq!(report.repaired, 0, "{report:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A top-level section of the snapshot's catalog that this app has no place for is not read at all (the catalog
    /// ignores what it doesn't know): each that holds something is counted, as an entry this app can't read, so the
    /// report doesn't read clean. One that holds nothing loses nothing and isn't. The sections this app does read are
    /// the catalog's own list.
    #[test]
    fn a_section_of_the_catalog_this_app_has_no_place_for_is_counted() {
        for section in ["photos", "albums", "stacks", "keyword_list", "folder_records", "next_photo"] {
            assert!(lightcraft::catalog_sections().contains(&section), "the catalog doesn't list {section:?} as a section");
        }
        assert!(!lightcraft::catalog_sections().contains(&"a_section_this_app_lacks"));
        let dir = temp("sections");
        write_rich_library(&dir, |_| {});
        let (_, clean) = lightcraft::load(&dir).unwrap();
        assert!(!clean.any_loss(), "{clean:?}");
        for (what, value, counted) in [
            ("a map", json!({"1": {"x": 1}}), 1),
            ("a list", json!([1, 2]), 1),
            ("a number", json!(7), 1),
            ("a string", json!("x"), 1),
            ("false", json!(false), 1),
            ("an empty map", json!({}), 0),
            ("an empty list", json!([]), 0),
            ("null", Value::Null, 0),
        ] {
            write_rich_library(&dir, |c| {
                c["a_section_this_app_lacks"] = value;
                c["another_section_it_lacks"] = json!({"y": 2});
            });
            let (cat, report) = lightcraft::load(&dir).unwrap();
            assert_eq!(report.other_unreadable, counted + 1, "{what}: {report:?}");
            assert!(report.any_loss(), "{what}: {report:?}");
            assert_eq!((cat.photos().count(), cat.albums().count(), cat.stacks().count()), (3, 2, 1), "{what}: the rest comes in");
        }
        // with an unreadable entry too (the catalog is then read piece by piece): each is counted by what it is
        write_rich_library(&dir, |c| {
            c["a_section_this_app_lacks"] = json!({"z": 3});
            c["albums"]["9"] = json!({"id": 9, "name": "Odd", "smart": {"aFieldThisBuildLacks": true}});
            c["next_album"] = json!(10);
        });
        let (cat, report) = lightcraft::load(&dir).unwrap();
        assert_eq!((report.albums_unreadable, report.other_unreadable), (1, 1), "{report:?}");
        assert_eq!(cat.albums().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every key of a LightCraft photo record lands somewhere in this app's `Photo`, with its value: a field renamed or
    /// removed here would otherwise be dropped from every import without a word. The record is the one LightCraft's own
    /// catalog code wrote for the tests above (so its keys are LightCraft's: the repository holds no other record to take
    /// them from), with a value given to every key that has one of its own (nothing empty, zero or false, which would
    /// look the same landed or lost), and the keys of the saved Versions and History steps.
    #[test]
    fn every_key_of_a_lightcraft_photo_lands_in_this_apps_photo() {
        /// The keys whose value is a develop settings record: this app's settings are another crate's to check, and a
        /// default value there isn't written back, so below them a key may be missing when its value is empty.
        const SETTINGS: [&str; 5] = ["develop", "settings", "before", "import_state", "import_look"];

        /// The paths of keys in `source` that `landed` lacks or holds another value of.
        fn lost(source: &Value, landed: &Value, at: &str, in_settings: bool, out: &mut Vec<String>) {
            match (source, landed) {
                (Value::Object(s), Value::Object(l)) => {
                    for (k, v) in s {
                        // renamed by `convert`: LightCraft's `serial` is this app's `camera_serial`
                        let k_here = if k == "serial" && l.contains_key("camera_serial") { "camera_serial" } else { k.as_str() };
                        // dropped, with a reason: this app's Subject mask holds no segmentation (a segmenter evaluates it
                        // per photo), so LightCraft's cached one has nowhere to go
                        if k == "seg" && s.get("kind").and_then(Value::as_str) == Some("subject") {
                            continue;
                        }
                        match l.get(k_here) {
                            Some(lv) => lost(v, lv, &format!("{at}.{k}"), in_settings || SETTINGS.contains(&k.as_str()), out),
                            None if in_settings && is_empty(v) => {}
                            None => out.push(format!("{at}.{k}: gone")),
                        }
                    }
                }
                (Value::Array(s), Value::Array(l)) => {
                    for (i, (sv, lv)) in s.iter().zip(l).enumerate() {
                        lost(sv, lv, &format!("{at}[{i}]"), in_settings, out);
                    }
                    if s.len() != l.len() {
                        out.push(format!("{at}: {} entries, {} landed", s.len(), l.len()));
                    }
                }
                // (below the settings, which another crate holds to their own values, a number or text is the same one)
                (Value::Number(s), Value::Number(l)) if !in_settings => {
                    let (s, l) = (s.as_f64().unwrap_or(f64::NAN), l.as_f64().unwrap_or(f64::NAN));
                    if (s - l).abs() > 1e-6 * s.abs().max(1.0) {
                        out.push(format!("{at}: {s} landed as {l}"));
                    }
                }
                (s, l) if !in_settings && s != l => out.push(format!("{at}: {s} landed as {l}")),
                _ => {}
            }
        }
        fn is_empty(v: &Value) -> bool {
            match v {
                Value::Null => true,
                Value::Bool(b) => !b,
                Value::Number(n) => n.as_f64() == Some(0.0),
                Value::String(s) => s.is_empty(),
                Value::Array(a) => a.is_empty(),
                Value::Object(o) => o.is_empty(),
            }
        }
        /// The keys of `record` that have no value of their own (outside the settings).
        fn unset(record: &Value, at: &str, out: &mut Vec<String>) {
            match record {
                Value::Object(o) => {
                    for (k, v) in o {
                        let here = format!("{at}.{k}");
                        if is_empty(v) {
                            out.push(here);
                        } else if !SETTINGS.contains(&k.as_str()) {
                            unset(v, &here, out);
                        }
                    }
                }
                Value::Array(a) => a.iter().enumerate().for_each(|(i, v)| unset(v, &format!("{at}[{i}]"), out)),
                _ => {}
            }
        }
        let with = |exposure: f64| {
            let mut d = develop();
            d["light"]["exposure"] = json!(exposure);
            d
        };
        let mut record: Value = serde_json::from_str(FORK_PHOTO).unwrap();
        record["develop"] = develop();
        let meta = &mut record["meta"];
        meta["focal_mm"] = json!(50.0);
        meta["aperture"] = json!(2.5);
        meta["shutter"] = json!("1/250");
        meta["location"] = json!("The chapel");
        meta["city"] = json!("Lyon");
        meta["state"] = json!("Rhone");
        meta["country"] = json!("France");
        meta["gps"] = json!([45.5, 4.5]);
        meta["title"] = json!("A title");
        meta["caption"] = json!("A caption");
        meta["alt_text"] = json!("Alt text");
        meta["extended_description"] = json!("A long description");
        meta["copyright"] = json!("(c) someone");
        meta["creator"] = json!("A creator");
        meta["keywords"] = json!(["Travel", "Italy"]);
        record["file_size"] = json!(123_456);
        record["captured"] = json!("2026-10-03T09:30:00");
        record["label"] = json!("red");
        record["deleted"] = json!(true);
        record["duration"] = json!(12.5);
        record["as_shot_wb"] = json!([5200.0, 10.0]);
        record["versions"] = json!([{"name": "Keeper", "created": "2026-10-04T09:00:00Z", "settings": with(0.2), "auto": true}]);
        record["history"] = json!([
            {"label": "Exposure", "settings": with(0.1)},
            {"label": "Contrast", "settings": with(0.4)},
            {"label": "Crop", "settings": with(0.5)},
        ]);
        record["history_cursor"] = json!(1);
        record["before"] = with(-0.4);
        record["import_state"] = with(0.3);
        record["import_look"] = with(0.6);
        // (every key has a value: an empty one would look the same landed or lost)
        let mut empty = Vec::new();
        unset(&record, "photo", &mut empty);
        assert!(empty.is_empty(), "keys of the record that hold nothing, so would not show a loss: {empty:?}");
        // (the record as LightCraft wrote it: what `convert` renames or drops counts as not landed unless said above)
        let mut converted = record.clone();
        let mut report = LegacyReport::default();
        lightcraft::convert(&mut converted, 0, &mut report);
        let photo: crate::Photo = serde_json::from_value(converted).expect("the record reads");
        let landed = serde_json::to_value(&photo).unwrap();
        let mut gone = Vec::new();
        lost(&record, &landed, "photo", false, &mut gone);
        assert!(gone.is_empty(), "keys of a LightCraft photo that this app's Photo does not hold, or holds another value of: {gone:?}");
        // and through the importer: the same record in a snapshot comes in with every edit field, and nothing counted
        let dir = temp("every-key");
        write_library(&dir, 10);
        let mut snap: Value = serde_json::from_slice(&std::fs::read(dir.join("catalog.snap")).unwrap()).unwrap();
        snap["catalog"]["photos"]["1"] = record;
        std::fs::write(dir.join("catalog.snap"), snapshot(10, &snap["catalog"])).unwrap();
        let (cat, report) = lightcraft::load(&dir).unwrap();
        let p = cat.photo(PhotoId(1)).unwrap();
        assert_eq!(
            (
                report.edits_unreadable,
                p.history.len(),
                p.history_cursor,
                p.versions.len(),
                p.before.is_some(),
                p.import_state.is_some(),
                p.import_look.is_some()
            ),
            (0, 3, Some(1), 1, true, true, true),
            "{report:?}"
        );
        assert_eq!(
            (
                p.before.as_ref().map(|b| b.light.exposure),
                p.import_state.as_ref().map(|b| b.light.exposure),
                p.import_look.as_ref().map(|b| b.light.exposure)
            ),
            (Some(-0.4), Some(0.3), Some(0.6))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! A custom metadata selection (`metadata: "custom"` with `metadataFields`) writes exactly the groups it names, in every
//! format, and nothing else: no other field, no thumbnail, maker note or history, no app name unless asked for. Reuses
//! the fixture, the walker and the per-group field lists of [`crate::tests_export_metadata_baseline`], which pins the
//! five other choices.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::export::{ExportOptions, ExportPreset, MetadataFields, MetadataGroup, MetadataPolicy as M, export_photo};
use crate::tests_export_metadata_baseline::{
    COPYRIGHT, CREATOR, Fixture, G, GROUPS, Kind, LAT, LON, NEVER, assemble, be32, count, exr_header, fields, fixture, group_fields, kinds, options,
    preset_groups, show,
};

fn key(g: G) -> &'static str {
    GROUPS.iter().find(|(x, _)| *x == g).map_or("", |(_, k)| k)
}

fn selection(groups: &[G]) -> MetadataFields {
    MetadataFields::of(&groups.iter().filter_map(|g| MetadataGroup::parse(key(*g))).collect::<Vec<_>>())
}

/// The export options of kind `k` with a custom selection of `groups`.
fn custom(k: Kind, groups: &[G]) -> ExportOptions {
    ExportOptions { metadata: M::Custom, metadata_fields: selection(groups), ..options(k, M::Custom, false, false) }
}

/// Export kind `k` of the fixture's rich photo (its raw DNG for a DNG) under `o`.
fn export(f: &mut Fixture, k: Kind, o: &ExportOptions) -> Result<crate::export::Exported, String> {
    let id = if k == Kind::RawDng { f.raw } else { f.rich };
    export_photo(&mut f.s, id, o, 1)
}

/// Export `groups` in every format and compare each file's fields with the groups' ([`assemble`]); an Original refuses.
/// The exported files, by kind.
fn check(f: &mut Fixture, groups: &[G], wrong: &mut Vec<String>) -> Vec<(Kind, Vec<u8>)> {
    let mut files = Vec::new();
    for k in kinds() {
        let at = format!("{k:?} [{}]", groups.iter().map(|g| key(*g)).collect::<Vec<_>>().join(", "));
        let r = export(f, k, &custom(k, groups));
        if k == Kind::OriginalSidecar {
            let e = r.err().unwrap_or_default();
            if !e.contains("custom metadata isn't available for Original") {
                wrong.push(format!("{at}: not refused: {e}"));
            }
            continue;
        }
        let e = match r {
            Ok(e) => e,
            Err(e) => {
                wrong.push(format!("{at}: {e}"));
                continue;
            }
        };
        let (got, want) = (fields(&e.contents().unwrap()), assemble(k, groups, false));
        if got != want {
            let extra: BTreeSet<_> = got.difference(&want).cloned().collect();
            let missing: BTreeSet<_> = want.difference(&got).cloned().collect();
            wrong.push(format!("{at}\n    appeared: {}\n    missing:  {}", show(&extra), show(&missing)));
        }
        files.push((k, e.into_contents().unwrap()));
    }
    files
}

/// The values of the fixture by group, to look for in a whole file (the numeric fields are left to the walker).
fn values(g: G) -> &'static [&'static str] {
    match g {
        G::Copyright => &["© 2026 Märta Öberg", "Nur mit Genehmigung", "example.invalid/rights"],
        G::Creator => &["Jürgen Weiß"],
        G::CreatorContact => &["Hauptstraße 1", "studio@example.invalid", "Fotografin", "+41 00 000 00 00"],
        G::Gps => &["22,54.41", "43,10.37"],
        G::PlaceNames => &["Zürich", "Großmünster", "Schweiz"],
        G::TitleCaption => &["Brücke im Nebel", "Früh am Morgen", "Überblick", "Redaktion", "Alt-Text ä", "Lange Beschreibung", "Exif-Beschreibung"],
        G::Categories => &["Reise", "01001000"],
        G::Keywords => &["Hütte", "Zermatt", "Places"],
        G::PersonKeywords => &["Anna Müller", "People"],
        G::CaptureTime => &["2012:03:04", "2012-03-04"],
        // (a raw DNG's UniqueCameraModel always names its camera)
        G::Camera => &["Camera Maker", "Model Ü1", "Lens Maker", "Zoom 24-70"],
        G::Exposure | G::Rating | G::DevelopSettings => &[],
        G::Software => &[lcc_brand::DISPLAY_NAME],
    }
}

/// `b` and every zlib stream in it that inflates (compressed PNG text and profiles, a deflated TIFF).
fn streams(b: &[u8]) -> Vec<Vec<u8>> {
    let mut out = vec![b.to_vec()];
    for i in 0..b.len().saturating_sub(2) {
        if b[i] == 0x78
            && matches!(b[i + 1], 0x01 | 0x5e | 0x9c | 0xda)
            && let Ok(d) = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&b[i..], 1 << 22)
        {
            out.push(d);
        }
    }
    out
}

/// Whether `text` is anywhere in `b`: as UTF-8, UTF-16 (either order), also inside an inflated stream.
fn holds(streams: &[Vec<u8>], text: &str) -> bool {
    let le: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let be: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
    streams.iter().any(|s| [text.as_bytes(), &le, &be].iter().any(|n| count(s, n) > 0))
}

/// The two selections the feature is for, copyright and position with and without the creator's name: in every format
/// exactly their fields, and no value of an unticked group anywhere in the file (as text, UTF-16 or compressed).
#[test]
fn copyright_and_position_alone_with_and_without_the_creator() {
    let mut f = fixture("custom-main");
    let mut wrong = Vec::new();
    for groups in [&[G::Copyright, G::Gps][..], &[G::Copyright, G::Creator, G::Gps]] {
        for (k, bytes) in check(&mut f, groups, &mut wrong) {
            let s = streams(&bytes);
            let unticked = GROUPS.iter().map(|(g, _)| *g).filter(|g| !groups.contains(g));
            let mut left: Vec<&str> = unticked.flat_map(values).copied().collect();
            left.extend(NEVER);
            for v in left.into_iter().filter(|v| holds(&s, v)) {
                wrong.push(format!("{k:?} [{}]: `{v}` is in the file", groups.iter().map(|g| key(*g)).collect::<Vec<_>>().join(", ")));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Each group alone, and every group but one, in every format: a field in the wrong group shows as appeared or missing.
#[test]
fn each_group_alone_and_each_group_left_out() {
    let mut f = fixture("custom-each");
    let mut wrong = Vec::new();
    for (g, _) in GROUPS {
        check(&mut f, &[g], &mut wrong);
        let rest: Vec<G> = GROUPS.iter().map(|(x, _)| *x).filter(|x| *x != g).collect();
        check(&mut f, &rest, &mut wrong);
    }
    assert!(wrong.is_empty(), "{} exports differ:\n{}", wrong.len(), wrong.join("\n"));
}

/// An empty selection writes no more than "None", and names the app nowhere: no XMP packet but a gain map's container,
/// no OpenEXR `software`, no DNG `Software`, and Render to DNG's camera model is the neutral one.
#[test]
fn an_empty_selection_writes_no_more_than_none_and_names_no_app() {
    let mut f = fixture("custom-empty");
    let mut wrong = Vec::new();
    for (k, bytes) in check(&mut f, &[], &mut wrong) {
        let none = fields(&export(&mut f, k, &options(k, M::None, false, false)).unwrap().into_contents().unwrap());
        let more: BTreeSet<_> = fields(&bytes).difference(&none).cloned().collect();
        if !more.is_empty() {
            wrong.push(format!("{k:?}: more than None: {}", show(&more)));
        }
        if count(&bytes, lcc_brand::DISPLAY_NAME.as_bytes()) > 0 {
            wrong.push(format!("{k:?}: names the app"));
        }
        if k == Kind::RenderedDng && count(&bytes, crate::export::NEUTRAL_CAMERA_MODEL.as_bytes()) == 0 {
            wrong.push(format!("{k:?}: no neutral camera model"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A photo with a position and no copyright, and one with a copyright and no position, under "copyright + GPS": each
/// file carries what the photo has of the two, and nothing of the other.
#[test]
fn a_photo_with_only_one_of_the_two_writes_only_that_one() {
    let mut f = fixture("custom-one");
    let mut ids = Vec::new();
    for (seed, name, meta) in [(10u8, "gps.jpg", json!({"gps": [LAT, LON]})), (200, "rights.jpg", json!({"copyright": "© Nur Rechte"}))] {
        // (pixels of their own: an identical file would be skipped as a duplicate)
        let img = lcc_raster::Rgba8::from_fn(40, 30, |x, y| [(x * 3) as u8, (y * 5) as u8, seed, 255]);
        let path = f.dir.join(name);
        std::fs::write(&path, crate::export::encode_image(&img, &ExportOptions { metadata: M::None, ..Default::default() }).unwrap()).unwrap();
        let before: BTreeSet<_> = f.s.catalog.photos().map(|p| p.id).collect();
        f.s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = f.s.catalog.photos().map(|p| p.id).find(|id| !before.contains(id)).unwrap();
        let mut meta = meta;
        meta["ids"] = json!([id.0]);
        f.s.execute("photo.setMeta", &meta).unwrap();
        ids.push(id);
    }
    let of = |g: G| -> BTreeSet<String> {
        crate::tests_export_metadata_baseline::group_fields(g).iter().flat_map(|l| l.iter()).map(|s| s.to_string()).collect()
    };
    let (gps, rights) = (of(G::Gps), of(G::Copyright));
    for k in kinds().into_iter().filter(|k| !matches!(k, Kind::OriginalSidecar | Kind::RawDng)) {
        for (id, has, lacks) in [(ids[0], &gps, &rights), (ids[1], &rights, &gps)] {
            let got = fields(&export_photo(&mut f.s, id, &custom(k, &[G::Copyright, G::Gps]), 1).unwrap().into_contents().unwrap());
            assert!(got.intersection(lacks).next().is_none(), "{k:?}: {}", show(&got));
            // a format writes the group where it can hold it (AVIF and OpenEXR hold no copyright status, XMP-only)
            assert!(got.intersection(has).next().is_some(), "{k:?}: {}", show(&got));
        }
    }
}

/// The resolution record of a file, where it has one: JFIF density, PNG `pHYs`, TIFF X/YResolution and unit, PSD 0x03ED.
fn resolution(b: &[u8]) -> Option<Vec<u8>> {
    if b.starts_with(&[0xff, 0xd8, 0xff, 0xe0]) {
        let n = usize::from(u16::from_be_bytes([b[4], b[5]]));
        return Some(b[6..4 + n].to_vec());
    }
    if b.starts_with(b"\x89PNG") {
        return b.windows(4).position(|w| w == b"pHYs").map(|p| b[p..p + 13].to_vec());
    }
    if b.starts_with(b"8BPS") {
        return b.windows(6).position(|w| w == b"8BIM\x03\xed").map(|p| b[p..p + 28].to_vec());
    }
    let t = lcc_tiff::Tiff::parse(b).ok()?;
    Some(format!("{:?}", [282u16, 283, 296].map(|tag| t.ifds[0].value(tag).cloned())).into_bytes())
}

/// Colour, gain map, resolution, dimensions and a DNG's camera model and orientation are the same under a custom
/// selection as under "All": metadata choices never touch them.
#[test]
fn technical_records_are_the_same_as_under_all() {
    let mut f = fixture("custom-technical");
    for k in kinds().into_iter().filter(|k| *k != Kind::OriginalSidecar) {
        let all = export(&mut f, k, &options(k, M::All, false, false)).unwrap();
        let technical = |b: &[u8]| -> Vec<(String, Vec<u8>)> {
            let kept = ["icc", "cicp", "colr", "iso21496", "item"];
            crate::tests_export_metadata_baseline::blocks(b).into_iter().filter(|x| kept.contains(&x.kind)).map(|x| (x.at, x.bytes)).collect()
        };
        let dng = |b: &[u8]| lcc_tiff::Tiff::parse(b).ok().map(|t| [274u16, 50708].map(|tag| format!("{:?}", t.ifds[0].value(tag))));
        for groups in [&[G::Copyright, G::Gps][..], &[]] {
            let e = export(&mut f, k, &custom(k, groups)).unwrap();
            assert_eq!(technical(&e.contents().unwrap()), technical(&all.contents().unwrap()), "{k:?} {groups:?}: colour or gain map records");
            assert_eq!(resolution(&e.contents().unwrap()), resolution(&all.contents().unwrap()), "{k:?} {groups:?}: resolution");
            assert_eq!((e.width, e.height), (all.width, all.height), "{k:?} {groups:?}: dimensions");
            if k == Kind::RawDng {
                assert_eq!(dng(&e.contents().unwrap()), dng(&all.contents().unwrap()), "{k:?} {groups:?}: orientation and camera model");
            }
        }
    }
}

/// What a custom selection did not write of what was ticked is said: Remove Location and Remove Person Info (still
/// winning), a private place, keys this version doesn't know (a key in another case is one), what a format can't hold.
/// A ticked position on a photo without one says nothing.
#[test]
fn what_was_ticked_and_not_written_is_said() {
    let mut f = fixture("custom-notes");
    let jpeg = |groups: &[G]| custom(Kind::Jpeg, groups);
    let run = |f: &mut Fixture, id, o: &ExportOptions| export_photo(&mut f.s, id, o, 1).unwrap();
    let rich = f.rich;
    // the switches win
    let e = run(&mut f, rich, &ExportOptions { remove_location: true, ..jpeg(&[G::Gps, G::PlaceNames]) });
    assert!(!fields(&e.contents().unwrap()).iter().any(|x| x.contains("GPS") || x.contains("City")), "{:?}", fields(&e.contents().unwrap()));
    assert!(e.warnings.iter().any(|w| w.contains("Remove Location Info is on")), "{:?}", e.warnings);
    let e = run(&mut f, rich, &ExportOptions { remove_person_info: true, ..jpeg(&[G::PersonKeywords]) });
    assert!(
        !fields(&e.contents().unwrap()).contains("Kw.Anna Müller") && e.warnings.iter().any(|w| w.contains("Remove Person Info is on")),
        "{:?}",
        e.warnings
    );
    // keys this version doesn't know (another case is another key) are named and not exported
    let o = ExportOptions::from_params(
        &json!({"format": "jpeg", "longEdge": 48, "metadata": "custom", "metadataFields": ["gps", "futureGroup", "Copyright"]}),
    )
    .unwrap();
    let e = run(&mut f, rich, &o);
    assert!(!fields(&e.contents().unwrap()).contains("Exif.IFD0.Copyright"));
    assert!(e.warnings.iter().any(|w| w.contains("futureGroup, Copyright")), "{:?}", e.warnings);
    // a format that can't hold a ticked group says so
    let e = run(&mut f, rich, &custom(Kind::Avif, &[G::CreatorContact]));
    assert!(e.warnings.iter().any(|w| w.contains("creator contact")), "{:?}", e.warnings);
    // a photo without a position: nothing withheld, nothing said
    let no_gps = f.no_gps;
    assert!(run(&mut f, no_gps, &jpeg(&[G::Gps])).warnings.is_empty());
    // a private place withholds the position and place names
    f.s.execute("map.saveLocation", &json!({"name": "Privat", "lat": LAT, "lon": LON, "radius": 500, "private": true})).unwrap();
    let e = run(&mut f, rich, &jpeg(&[G::Gps, G::PlaceNames]));
    assert!(!fields(&e.contents().unwrap()).iter().any(|x| x.contains("GPS") || x.contains("City")), "{:?}", fields(&e.contents().unwrap()));
    assert!(e.warnings.iter().any(|w| w.contains("private location")), "{:?}", e.warnings);
}

/// A raw DNG without the develop settings carries nothing of them: no mask name, no generative fill prompt, nothing of a
/// flat-field reference (its camera serial, file name). With them ticked, they are there.
#[test]
fn a_dng_without_develop_settings_carries_nothing_of_the_edit() {
    use lcc_develop::{EmbeddedVignettingMap, GenFill, Mask, Spot, SpotMode, VignettingMapId, VignettingMapOrigin};
    let mut f = fixture("custom-develop");
    let origin =
        VignettingMapOrigin { serial: Some("BaselineFlatSerial".into()), file_name: Some("BaselineFlatRef.NEF".into()), ..Default::default() };
    let map = EmbeddedVignettingMap::from_ev([32, 24], [4, 3], None, origin, &(0..12).map(|i| f64::from(i) / 11.0).collect::<Vec<_>>()).unwrap();
    let id = VignettingMapId::of(&map);
    let record = lcc_catalog::VignettingMapRecord { map, photo: None, added: String::new(), withdrawn: false };
    f.s.catalog.apply(lcc_catalog::Op::AddVignettingMap { id: id.clone(), record: Box::new(record) }).unwrap();
    let mut d = (*f.s.catalog.photo(f.raw).unwrap().develop).clone();
    d.optics.vignetting_calibration = Some(id);
    d.masks.push(Mask { name: "BaselineMaskName".into(), ..Default::default() });
    let mut spot = Spot { mode: SpotMode::Generate, ..Default::default() };
    spot.generated = Some(GenFill { id: "00000000000000a1".into(), prompt: "BaselinePrompt".into(), ..Default::default() });
    d.spots.push(spot);
    f.s.catalog.apply(lcc_catalog::Op::SetDevelop { id: f.raw, settings: Arc::new(d), label: "Edit".into(), edited: None }).unwrap();
    let edit = ["BaselineMaskName", "BaselinePrompt", "BaselineFlatSerial", "BaselineFlatRef.NEF"];
    for (groups, carried) in [(&[G::Copyright, G::Gps][..], false), (&[G::Copyright, G::DevelopSettings], true)] {
        let e = export_photo(&mut f.s, f.raw, &custom(Kind::RawDng, groups), 1).unwrap();
        let s = streams(&e.contents().unwrap());
        for v in edit {
            assert_eq!(holds(&s, v), carried, "{groups:?}: {v}");
        }
    }
}

/// Settings with a custom selection, from a caller (refused when wrong) and stored (read as no group when wrong):
/// missing, null, empty, not a list, duplicates, unknown keys, beside another choice, for an Original. The five choices
/// write no `metadataFields`; a selection with unknown keys comes back whole from stored settings.
#[test]
fn custom_settings_from_a_caller_and_from_stored_settings() {
    let caller = |v: Value| ExportOptions::from_params(&v);
    let stored = |v: Value| ExportOptions::from_json(&v);
    let groups = |o: &ExportOptions| o.metadata_fields.groups.iter().map(|g| g.key()).collect::<Vec<_>>();
    for bad in
        [json!({"metadata": "custom"}), json!({"metadata": "custom", "metadataFields": null}), json!({"metadata": "custom", "metadataFields": "gps"})]
    {
        assert!(caller(bad.clone()).is_err(), "{bad}");
        let o = stored(bad.clone());
        assert_eq!((o.metadata, groups(&o)), (M::Custom, vec![]), "{bad}: no group");
    }
    assert!(caller(json!({"metadata": "custom", "metadataFields": [1]})).is_err());
    assert_eq!(groups(&stored(json!({"metadata": "custom", "metadataFields": [1, "gps"]}))), ["gps"]);
    assert_eq!(groups(&caller(json!({"metadata": "custom", "metadataFields": []})).unwrap()), Vec::<&str>::new());
    let o = caller(json!({"metadata": "custom", "metadataFields": ["gps", "copyright", "gps", "futureGroup", "GPS"]})).unwrap();
    assert_eq!((groups(&o), o.metadata_fields.unknown.clone()), (vec!["copyright", "gps"], vec!["futureGroup".to_string(), "GPS".to_string()]));
    assert!(caller(json!({"metadata": "all", "metadataFields": ["gps"]})).is_err(), "beside another choice");
    assert_eq!(stored(json!({"metadata": "all", "metadataFields": ["gps"]})).metadata_fields, MetadataFields::default(), "ignored");
    assert!(caller(json!({"format": "original", "metadata": "custom", "metadataFields": ["gps"]})).is_err());
    // a stored selection comes back whole: known keys in their order, unknown ones as they were
    let back = ExportOptions::known_keys_only(&o.to_json());
    assert_eq!(back["metadataFields"], json!(["copyright", "gps", "futureGroup", "GPS"]));
    assert_eq!(back["metadata"], json!("custom"));
    assert_eq!(stored(back), o);
    // the five choices write no selection: their settings are exactly as before
    for m in [M::All, M::AllExceptCamera, M::Copyright, M::CopyrightContact, M::None] {
        let j = ExportOptions { metadata: m, metadata_fields: MetadataFields::of(&[MetadataGroup::Gps]), ..Default::default() }.to_json();
        assert!(j.get("metadataFields").is_none(), "{m:?}: {j}");
    }
}

/// A preset combined with the caller's own options: a choice of the caller's own drops a custom preset's selection, a
/// selection of the caller's own replaces the preset's, a selection never goes with another choice. Export with Previous
/// gives the same file. Preset import takes the same groups in another order for the same preset, other groups not.
#[test]
fn presets_combined_with_the_callers_options() {
    let mut f = fixture("custom-presets");
    let preset = |name: &str, params: Value| ExportPreset { name: name.into(), params, unmapped: vec![], group: String::new() };
    f.s.export_presets.push(preset("Mine", json!({"format": "jpeg", "longEdge": 48, "metadata": "custom", "metadataFields": ["copyright", "gps"]})));
    f.s.export_presets.push(preset("Rights", json!({"format": "jpeg", "longEdge": 48, "metadata": "copyright"})));
    let params = |s: &crate::Session, own: Value| s.export_params(&own).unwrap();
    let rich = f.rich;
    let bytes = |f: &mut Fixture, o: &ExportOptions| export_photo(&mut f.s, rich, o, 1).unwrap().into_contents().unwrap();
    // custom preset, the caller says "all": the stored selection doesn't ride along, the result is plain "all"
    let p = params(&f.s, json!({"preset": "Mine", "metadata": "all"}));
    assert!(p.get("metadataFields").is_none(), "{p}");
    let o = ExportOptions::from_params(&p).unwrap();
    let plain = ExportOptions::from_params(&json!({"format": "jpeg", "longEdge": 48, "metadata": "all"})).unwrap();
    assert_eq!(o, plain);
    assert_eq!(bytes(&mut f, &o), bytes(&mut f, &plain));
    // copyright preset, the caller says custom without groups, or gives groups alone: refused
    assert!(ExportOptions::from_params(&params(&f.s, json!({"preset": "Rights", "metadata": "custom"}))).is_err());
    assert!(ExportOptions::from_params(&params(&f.s, json!({"preset": "Rights", "metadataFields": ["gps"]}))).is_err());
    // custom preset, the caller gives groups: they replace the preset's, not added to them
    let o = ExportOptions::from_params(&params(&f.s, json!({"preset": "Mine", "metadataFields": ["creator"]}))).unwrap();
    assert_eq!(o.metadata_fields, MetadataFields::of(&[MetadataGroup::Creator]));
    // Export with Previous: the params as remembered, read as stored settings, give the same selection and file
    let first = params(&f.s, json!({"preset": "Mine"}));
    let again = ExportOptions::known_keys_only(&ExportOptions::without_chosen_folder(first.clone()));
    let (a, b) = (ExportOptions::from_params(&first).unwrap(), ExportOptions::from_params(&again).unwrap());
    assert_eq!(a, b);
    assert_eq!(bytes(&mut f, &a), bytes(&mut f, &b));
    // preset import: the same groups in another order are the same preset; other groups are another one
    let found = |groups: Value| crate::cmd::export_preset_files::Found {
        preset: preset("Mine", json!({"format": "jpeg", "longEdge": 48, "metadata": "custom", "metadataFields": groups})),
        file: "mine.lcpreset".into(),
    };
    let rows =
        crate::cmd::export_preset_files::add_found(&mut f.s, vec![found(json!(["gps", "copyright"])), found(json!(["copyright"]))], true).unwrap();
    assert_eq!(rows[0]["skipped"], json!(true), "{rows:?}");
    assert!(rows[1].get("skipped").is_none(), "{rows:?}");
}

/// What the Export dialog's window starts from and says follows the field lists the baseline pins: a choice's groups
/// ([`MetadataGroup::of_choice`]) are the groups it writes, and a format holds a group ([`MetadataGroup::held_by`])
/// exactly when the file can carry one of its fields (AVIF: Exif; OpenEXR: its attributes; develop settings: a DNG of
/// the raw data).
#[test]
fn the_dialogs_groups_of_a_choice_and_of_a_format_follow_the_field_lists() {
    let to_group = |g: G| MetadataGroup::parse(key(g)).unwrap();
    for m in [M::All, M::AllExceptCamera, M::Copyright, M::CopyrightContact, M::None] {
        for (loc, person) in [(false, false), (true, false), (false, true), (true, true)] {
            for k in kinds() {
                let format = options(k, m, loc, person).format;
                let mut want: BTreeSet<MetadataGroup> = preset_groups(m, loc, person).into_iter().map(to_group).collect();
                if k == Kind::RawDng {
                    want.insert(MetadataGroup::DevelopSettings);
                }
                assert_eq!(MetadataGroup::of_choice(m, format, loc, person), want, "{m:?} {k:?} loc {loc} person {person}");
            }
        }
    }
    for k in kinds() {
        let format = options(k, M::All, false, false).format;
        for (g, _) in GROUPS {
            let [exif, _, exr] = group_fields(g);
            let want = match (g, k) {
                (_, Kind::OriginalSidecar) => false,
                (G::DevelopSettings, _) => k == Kind::RawDng,
                (_, Kind::Avif | Kind::AvifGainMap) => !exif.is_empty(),
                (_, Kind::Exr) => !exr.is_empty(),
                _ => true,
            };
            assert_eq!(to_group(g).held_by(format), want, "{g:?} in {k:?}");
        }
    }
}

/// The dialog's "can't hold" note against what is written: OpenEXR and AVIF hold a group exactly when a selection of
/// that group alone puts something of the photo into the header or the Exif block. (The app's name and the develop
/// settings are no part of the photo's record.)
#[test]
fn a_format_holds_a_group_exactly_when_its_writer_writes_it() {
    let f = fixture("custom-held-by");
    let photo = f.s.catalog.photo(f.rich).unwrap();
    let empty = lcc_meta::Metadata::default();
    for (g, _) in GROUPS {
        let g = MetadataGroup::parse(key(g)).unwrap();
        if matches!(g, MetadataGroup::Software | MetadataGroup::DevelopSettings) {
            continue;
        }
        let o = ExportOptions { metadata: crate::export::MetadataPolicy::Custom, metadata_fields: MetadataFields::of(&[g]), ..Default::default() };
        let written = crate::export::custom_metadata(photo, &f.s.catalog, &o);
        assert_ne!(written, empty, "{g:?}: the fixture states it");
        let exr = lcc_meta::exr_carries(&written) != empty;
        assert_eq!(g.held_by(crate::export::ExportFormat::Exr), exr, "{g:?} in OpenEXR");
        let exif = lcc_meta::write_exif(&written).unwrap() != lcc_meta::write_exif(&empty).unwrap();
        assert_eq!(g.held_by(crate::export::ExportFormat::Avif), exif, "{g:?} in AVIF");
    }
}

/// Every part of an HDR file but its Exif and XMP, in file order: the encoded image data, the gain map image with its
/// parameters, the colour records, the structure. Only what says where a part sits is taken out, as it moves with the
/// metadata's length: a JPEG's MPF size of the first image and offset of the second, an AVIF's item offsets (`iloc`,
/// used to find each item instead).
fn all_but_metadata(b: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    if b.starts_with(&[0xff, 0xd8]) {
        let end = b.windows(5).position(|w| w == [0xff, 0xd9, 0xff, 0xd8, 0xff]).map_or(b.len(), |p| p + 2);
        let mut i = 2;
        while b[i + 1] != 0xda {
            let n = 2 + usize::from(u16::from_be_bytes([b[i + 2], b[i + 3]]));
            let mut seg = b[i..i + n].to_vec();
            if seg[4..].starts_with(b"MPF\0") {
                // the two 16-byte image entries end the segment: attributes, size, offset, dependents
                seg[n - 28..n - 24].fill(0);
                seg[n - 8..n - 4].fill(0);
            }
            if b[i + 1] != 0xe1 {
                out.push((format!("segment {:02x}", b[i + 1]), seg));
            }
            i += n;
        }
        out.push(("image data".into(), b[i..end].to_vec()));
        out.push(("gain map image".into(), b[end..].to_vec()));
    } else if b.starts_with(b"\x89PNG") {
        let mut i = 8;
        while i + 12 <= b.len() {
            let n = 12 + be32(&b[i..]);
            let ty = String::from_utf8_lossy(&b[i + 4..i + 8]).to_string();
            if ty != "eXIf" && !(ty == "iTXt" && b[i + 8..].starts_with(b"XML:com.adobe.xmp")) {
                out.push((ty, b[i..i + n].to_vec()));
            }
            i += n;
        }
    } else {
        // ISOBMFF (AVIF) and the JPEG XL container
        let boxes = |b: &[u8], at: usize| {
            let (mut v, mut i) = (Vec::new(), 0);
            while i + 8 <= b.len() {
                let n = if be32(&b[i..]) == 0 { b.len() - i } else { be32(&b[i..]) };
                assert!(n >= 8 && i + n <= b.len(), "a box of {n} bytes at {}", at + i);
                v.push((String::from_utf8_lossy(&b[i + 4..i + 8]).to_string(), at + i, n));
                i += n;
            }
            v
        };
        for (ty, at, n) in boxes(b, 0) {
            match ty.as_str() {
                "Exif" | "xml " | "mdat" => {}
                "meta" => {
                    let inner = boxes(&b[at + 12..at + n], at + 12);
                    let find = |t: &str| inner.iter().find(|x| x.0 == t).map(|x| &b[x.1 + 8..x.1 + x.2]);
                    let iinf = find("iinf").unwrap();
                    let kinds: Vec<(usize, String)> = boxes(&iinf[if iinf[0] == 0 { 6 } else { 8 }..], 0)
                        .iter()
                        .map(|x| &iinf[if iinf[0] == 0 { 6 } else { 8 }..][x.1 + 8..x.1 + x.2])
                        .map(|d| (usize::from(u16::from_be_bytes([d[4], d[5]])), String::from_utf8_lossy(&d[8..12]).to_string()))
                        .collect();
                    for (id, data) in item_data(b, find("iloc").unwrap(), find("idat").unwrap_or_default()) {
                        let kind = &kinds.iter().find(|k| k.0 == id).unwrap().1;
                        if kind != "Exif" {
                            out.push((format!("item {id} {kind}"), data));
                        }
                    }
                    out.extend(inner.iter().filter(|x| x.0 != "iloc").map(|x| (x.0.clone(), b[x.1..x.1 + x.2].to_vec())));
                }
                _ => out.push((ty, b[at..at + n].to_vec())),
            }
        }
    }
    out
}

/// The bytes of every item an AVIF's `iloc` box lists (ISO/IEC 14496-12, versions 0 to 2), from the file or `idat`.
fn item_data(file: &[u8], iloc: &[u8], idat: &[u8]) -> Vec<(usize, Vec<u8>)> {
    let version = iloc[0];
    let mut at = 4;
    let mut take = |n: usize| {
        at += n;
        iloc[at - n..at].iter().fold(0usize, |v, &x| (v << 8) | usize::from(x))
    };
    let sizes = take(2);
    let [offset_size, length_size, base_size, index_size] = [12, 8, 4, 0].map(|s| (sizes >> s) & 15);
    let count = take(if version < 2 { 2 } else { 4 });
    (0..count)
        .map(|_| {
            let id = take(if version < 2 { 2 } else { 4 });
            let method = if version > 0 { take(2) & 15 } else { 0 };
            take(2);
            let base = take(base_size);
            let mut data = Vec::new();
            for _ in 0..take(2) {
                if version > 0 {
                    take(index_size);
                }
                let (offset, length) = (base + take(offset_size), take(length_size));
                data.extend(&if method == 1 { idat } else { file }[offset..offset + length]);
            }
            (id, data)
        })
        .collect()
}

/// A custom selection leaves the picture of every HDR file as it is under "All": the encoded image data, the gain map
/// image and its parameters and the colour signalling are the same bytes; only the Exif and XMP differ, and with their
/// length the places of the parts after them. Gain map JPEG, AVIF and JPEG XL; PQ PNG, AVIF and JPEG XL; HLG AVIF.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_picture_of_every_hdr_file_is_the_same_as_under_all() {
    use crate::export::{ExportFormat as F, HdrCurve, HdrMode, Resize};
    use lcc_codecs::gainmap;
    // the demo library's sunset: a sun far above SDR white
    let mut s = crate::Session::with_demo();
    let id = s.catalog.photos().find(|p| p.meta.title == "Golden horizon").map(|p| p.id).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.hdr", &json!({"enabled": true, "maxEv": 3})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": [id.0], "copyright": COPYRIGHT, "creator": CREATOR, "gps": [LAT, LON]})).unwrap();
    let variants = [
        ("gain map JPEG", F::Jpeg, HdrMode::SingleLayer, HdrCurve::Pq),
        ("gain map AVIF", F::Avif, HdrMode::GainMap, HdrCurve::Pq),
        ("gain map JPEG XL", F::Jxl, HdrMode::GainMap, HdrCurve::Pq),
        ("PQ PNG", F::Png, HdrMode::SingleLayer, HdrCurve::Pq),
        ("PQ AVIF", F::Avif, HdrMode::SingleLayer, HdrCurve::Pq),
        ("HLG AVIF", F::Avif, HdrMode::SingleLayer, HdrCurve::Hlg),
        ("PQ JPEG XL", F::Jxl, HdrMode::SingleLayer, HdrCurve::Pq),
    ];
    let mut wrong = Vec::new();
    for (name, format, hdr_mode, hdr_transfer) in variants {
        let all =
            ExportOptions { format, hdr: true, hdr_mode, hdr_transfer, resize: Some(Resize::long_edge(320)), metadata: M::All, ..Default::default() };
        let chosen = ExportOptions { metadata: M::Custom, metadata_fields: selection(&[G::Copyright, G::Gps]), ..all.clone() };
        let (a, c) = (
            export_photo(&mut s, id, &all, 1).unwrap().into_contents().unwrap(),
            export_photo(&mut s, id, &chosen, 1).unwrap().into_contents().unwrap(),
        );
        assert!(all.hdr_output() && fields(&c).len() < fields(&a).len(), "{name}: an HDR file with less metadata");
        let (pa, pc) = (all_but_metadata(&a), all_but_metadata(&c));
        let names = |p: &[(String, Vec<u8>)]| p.iter().map(|x| x.0.clone()).collect::<Vec<_>>();
        assert_eq!(names(&pa), names(&pc), "{name}: the parts of the file");
        wrong.extend(pa.iter().zip(&pc).filter(|(x, y)| x != y).map(|(x, _)| format!("{name}: {}", x.0)));
        // the app's own readers see the same gain map: its samples and its parameters
        let map = |b: &[u8]| match format {
            _ if !name.starts_with("gain map") => None,
            F::Jpeg => gainmap::read_jpeg(b).map(|g| (g.gain.data, format!("{:?}", g.meta))),
            F::Avif => gainmap::read_avif(b).map(|g| (g.gain.data, format!("{:?}", g.meta))),
            _ => gainmap::read_jxl(b).map(|g| (g.gain.data, format!("{:?}", g.meta))),
        };
        let (ma, mc) = (map(&a), map(&c));
        assert_eq!(
            ma.as_ref().is_some_and(|m| m.0.iter().min() < m.0.iter().max()),
            name.starts_with("gain map"),
            "{name}: a map with a picture in it"
        );
        if ma != mc {
            wrong.push(format!("{name}: the gain map read back"));
        }
    }
    assert!(wrong.is_empty(), "{} parts differ:\n{}", wrong.len(), wrong.join("\n"));
}

/// What the manual says of the two formats with limits. OpenEXR's `owner` is the copyright notice, or the creator name
/// when Copyright isn't ticked or the photo has no notice; a creator that finds it taken is said. AVIF holds of
/// Copyright the notice and of Title & caption the caption, and the warning names the rest.
#[test]
fn what_openexr_and_avif_hold_of_a_selection() {
    let mut f = fixture("custom-limits");
    let owner = |f: &mut Fixture, id, groups: &[G]| {
        let e = export_photo(&mut f.s, id, &custom(Kind::Exr, groups), 1).unwrap();
        (
            exr_header(&e.contents().unwrap()).owner.map(|t| String::from_utf8(t.bytes().to_vec()).unwrap()),
            e.warnings.iter().any(|w| w.contains("creator")),
        )
    };
    let (rich, other) = (f.rich, f.no_gps);
    assert_eq!(owner(&mut f, rich, &[G::Copyright]), (Some(COPYRIGHT.into()), false));
    assert_eq!(owner(&mut f, rich, &[G::Creator]), (Some(CREATOR.into()), false));
    assert_eq!(owner(&mut f, rich, &[G::Copyright, G::Creator]), (Some(COPYRIGHT.into()), true));
    f.s.execute("photo.setMeta", &json!({"ids": [other.0], "copyright": ""})).unwrap();
    assert_eq!(owner(&mut f, other, &[G::Copyright, G::Creator]), (Some(CREATOR.into()), false));
    assert_eq!(owner(&mut f, other, &[G::Copyright]), (None, false));
    #[cfg(not(target_arch = "wasm32"))]
    {
        let e = export(&mut f, Kind::Avif, &custom(Kind::Avif, &[G::Copyright, G::TitleCaption])).unwrap();
        let m = lcc_meta::extract(&e.contents().unwrap());
        assert_eq!((m.copyright.as_deref(), m.caption.as_deref()), (Some(COPYRIGHT), Some("Früh am Morgen")));
        assert_eq!((m.usage_terms, m.copyright_url, m.title, m.headline), (None, None, None, None));
        assert!(e.warnings.iter().any(|w| w.contains("AVIF") && w.contains("title")), "{:?}", e.warnings);
    }
}

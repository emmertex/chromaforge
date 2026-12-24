//! Browsed (Local) raws render with their camera body's profile, worked out at render time
//! (OneSlips, LR-PROF-BODY): nothing stored, no sidecar, not edited; a body default set after the
//! folder was browsed shows at once; a photo given its own profile keeps it. Bodies come from the
//! serial number, the file's when the catalog has none, never from a renamed file's number.

use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::Session;
use crate::profile_bodies::{ImportProfile, body_from, file_body};

const BODY: &str = "Canon EOS R5 C|653499300171";

fn browsed(s: &mut Session, path: &str, serial: &str) -> PhotoId {
    let id = s.catalog.alloc_photo_id();
    let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy().to_string();
    let mut p = Photo::new(id, Source::File { path: path.into() }, &name, "CR3", 100, 100, "2026-01-01");
    p.kind = MediaKind::Raw;
    p.meta.camera = "Canon EOS R5 C".into();
    p.meta.camera_model = "Canon EOS R5 C".into();
    p.meta.camera_serial = serial.into();
    p.local = true;
    p.set_local_baseline();
    s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn rendered_camera(s: &mut Session, id: PhotoId) -> String {
    s.render_job(id, 64, 64, false, true).unwrap().settings.profile.camera.clone()
}

#[test]
fn a_browsed_raw_renders_with_its_body_profile_without_being_edited() {
    let dir = std::env::temp_dir().join(format!("cf-browse-profile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("IMG_0001.CR3");
    let mut s = Session::new();
    s.body_profiles.insert(BODY.into(), "lc".into());
    let id = browsed(&mut s, &path.to_string_lossy(), "653499300171");
    let before = s.catalog.photo(id).unwrap().clone();
    assert_eq!(rendered_camera(&mut s, id), "lc", "the body's profile");
    for job in [s.thumb_job(id, 256).unwrap(), s.loupe_job(id, 64, 64, true).unwrap()] {
        assert_eq!(job.settings.profile.camera, "lc");
    }
    assert_eq!(s.export_job(id, 64, 64, Default::default(), Default::default()).unwrap().settings.profile.camera, "lc");
    // nothing stored: the record, its edit state and its Local baseline are as browsed
    let after = s.catalog.photo(id).unwrap();
    assert_eq!(after.develop.profile.camera, "");
    assert!(after.edited.is_none() && !after.is_edited() && after.untouched_local());
    assert!(std::sync::Arc::ptr_eq(&before, after), "the catalog record is untouched");
    assert!(std::fs::read_dir(&dir).unwrap().next().is_none(), "no sidecar written");
    // the same settings every time, so render caches keep working
    let (a, b) = (s.render_job(id, 64, 64, false, true).unwrap(), s.render_job(id, 64, 64, false, true).unwrap());
    assert!(std::sync::Arc::ptr_eq(&a.settings, &b.settings) && a.key == b.key);
    // an imported photo keeps what it has
    let mut p = (**s.catalog.photo(id).unwrap()).clone();
    let lib = s.catalog.alloc_photo_id();
    (p.id, p.local, p.source) = (lib, false, Source::File { path: dir.join("IMG_0009.CR3").to_string_lossy().into() });
    s.commit("Import", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    assert_eq!(rendered_camera(&mut s, lib), "");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The loupe shows a picture only while its look matches the one the view asks for. A browsed raw is made with its
/// body's profile, so that is the look the view asks for too.
#[test]
fn a_browsed_raws_pictures_have_the_look_its_view_asks_for() {
    let mut s = Session::new();
    s.body_profiles.insert(BODY.into(), "lc".into());
    let id = browsed(&mut s, "/nonexistent/IMG_0004.CR3", "653499300171");
    for apply_crop in [true, false] {
        let want = s.placement_of(id, apply_crop).unwrap().look;
        let job = s.render_job(id, 64, 64, false, apply_crop).unwrap();
        assert!(job.placement.unwrap().look.close_to(&want), "the view's render, cropped: {apply_crop}");
    }
    let want = s.placement_of(id, true).unwrap().look;
    assert!(s.thumb_job(id, 256).unwrap().placement.unwrap().look.close_to(&want), "its thumbnail");
}

#[test]
fn a_body_default_set_after_browsing_applies_to_photos_already_browsed() {
    let mut s = Session::new();
    let id = browsed(&mut s, "/nonexistent/IMG_0002.CR3", "653499300171");
    let other = browsed(&mut s, "/nonexistent/IMG_0003.CR3", "653499300174");
    assert_eq!(rendered_camera(&mut s, id), "", "no default yet: the camera's");
    let first = s.render_job(id, 64, 64, false, true).unwrap().key;
    s.execute("profile.setBodyDefault", &json!({"id": "lc", "photo": id.0})).unwrap();
    assert_eq!(s.body_profiles.get(BODY).map(String::as_str), Some("lc"));
    let job = s.render_job(id, 64, 64, false, true).unwrap();
    assert_eq!(job.settings.profile.camera, "lc");
    assert_ne!(job.key, first, "it renders again");
    assert_eq!(rendered_camera(&mut s, other), "", "the other body keeps the camera default");
    assert!(s.catalog.photo(id).unwrap().edited.is_none());
    // cleared again: back to the camera's default
    s.execute("profile.setBodyDefault", &json!({"id": "", "body": BODY})).unwrap();
    assert_eq!(rendered_camera(&mut s, id), "");
}

#[test]
fn a_browsed_photo_given_its_own_profile_keeps_it() {
    let mut s = Session::new();
    s.body_profiles.insert(BODY.into(), "lc".into());
    let id = browsed(&mut s, "/nonexistent/IMG_0004.CR3", "653499300171");
    // the user picks the camera's default for this photo: an edit, kept over the body's
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.profile.camera = String::new();
    d.light.exposure = 0.5;
    s.set_develop(id, d, "Profile").unwrap();
    assert!(s.catalog.photo(id).unwrap().edited.is_some());
    assert_eq!(rendered_camera(&mut s, id), "");
}

/// The Import panel's camera profile is for the import: a browsed raw renders, and is prepared and
/// cached, with its body's own profile whatever the panel says (as in OneSlips), so a change
/// there neither changes nor invalidates what the browse view shows.
#[test]
fn the_import_panel_choice_never_changes_how_a_browsed_photo_renders() {
    let mut s = Session::new();
    s.body_profiles.insert(BODY.into(), "lc".into());
    let id = browsed(&mut s, "/nonexistent/IMG_0005.CR3", "653499300171");
    let plain = browsed(&mut s, "/nonexistent/IMG_0006.CR3", "653499300174");
    let seen = |s: &mut Session| {
        let (r, t) = (s.render_job(id, 64, 64, false, true).unwrap(), s.thumb_job(id, 256).unwrap());
        let (q, pl) = (s.quick_view_job(id, 64, true).unwrap(), s.placement_of(id, true).unwrap());
        (r.settings.profile.camera.clone(), r.key, t.key, q.key, pl, s.render_job(plain, 64, 64, false, true).unwrap().key)
    };
    let before = seen(&mut s);
    assert_eq!(before.0, "lc", "the body's own profile");
    for choice in [
        ImportProfile::PerBody([(BODY.to_string(), String::new())].into()),
        ImportProfile::All(String::new()),
        ImportProfile::All("lc".into()),
        ImportProfile::PerBody(Default::default()),
        ImportProfile::Auto,
    ] {
        s.import_profile_choice = choice.clone();
        assert_eq!(seen(&mut s), before, "{choice:?}: the same picture, the same cache keys");
    }
    s.import_profile_choice = ImportProfile::All("lc".into());
    assert_eq!(rendered_camera(&mut s, plain), "", "a body with no default: the camera's, whatever the panel says");
    // the import applies the panel's choice: added to the library, the record holds it
    s.execute("photo.addToLibrary", &json!({"ids": [id.0, plain.0]})).unwrap();
    for i in [id, plain] {
        let p = s.catalog.photo(i).unwrap();
        assert!(!p.local);
        assert_eq!(p.develop.profile.camera, "lc");
        assert_eq!(rendered_camera(&mut s, i), "lc");
    }
    s.import_profile_choice = ImportProfile::Auto;
}

#[test]
fn a_browsed_raw_shown_with_its_body_profile_is_still_as_shot() {
    let mut s = Session::new();
    s.body_profiles.insert(BODY.into(), "lc".into());
    // A browsed raw shown with its body's profile is still as shot (`import::looks_as_shot`):
    // culling may show its camera JPEG, and the photo as rendered agrees with the record.
    let shot = browsed(&mut s, "/nowhere/IMG_0002.CR3", "653499300171");
    let settings = std::sync::Arc::new(s.catalog.photo(shot).unwrap().camera_defaults());
    s.commit("As shot", Op::SetDevelop { id: shot, settings, label: "As shot".into(), edited: None }).unwrap();
    let shown = s.rendered_photo_of(shot).unwrap();
    assert_eq!(shown.develop.profile.camera, "lc", "rendered with the body's profile");
    assert!(crate::import::looks_as_shot(s.catalog.photo(shot).unwrap()), "the record is as shot");
    assert!(crate::import::looks_as_shot(&shown), "and so is the photo as rendered");
}

#[test]
fn file_name_bodies_are_camera_names_never_a_renamed_files_number() {
    for (name, body) in [
        ("_SA94454.ARW", Some("SA")),
        ("IMG_0001.CR3", Some("IM")),
        ("_74_0338.CR3", Some("74")),
        ("_71_2012.CR3", Some("71")),
        ("10-B+B-0042.CR3", None),
        ("11-B+B-0043.CR3", None),
        ("1-B+B-0001.CR3", None),
        ("20_ceremony.CR3", None),
        ("07 vows.CR3", None),
        ("A", None),
        ("", None),
        ("__", None),
        ("éé0001.CR3", None),
    ] {
        assert_eq!(file_body(name).as_deref(), body, "{name}");
    }
    assert_eq!(body_from("653499300171", "10-B+B-0042.CR3").as_deref(), Some("653499300171"), "a serial wins");
    assert_eq!(body_from(" ", "10-B+B-0042.CR3"), None);
}

#[test]
fn a_raw_catalogued_without_a_serial_is_known_by_its_files() {
    use lcc_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value, tags as t};
    let dir = std::env::temp_dir().join(format!("cf-browse-serial-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("10-B+B-0042.CR3");
    let ifd = IfdBuilder::new()
        .with(t::MAKE, Value::Ascii("Canon".into()))
        .with(t::MODEL, Value::Ascii("Canon EOS R5 C".into()))
        .with(t::CAMERA_SERIAL_NUMBER, Value::Ascii("653499300171".into()));
    std::fs::write(&path, TiffWriter::new(ByteOrder::Little, false).write(&[ifd]).unwrap()).unwrap();
    let mut s = Session::new();
    s.body_profiles.insert(BODY.into(), "lc".into());
    // browsed before the app kept serials: none in the catalog, and the name names no body
    let id = browsed(&mut s, &path.to_string_lossy(), "");
    let p = s.catalog.photo(id).unwrap().clone();
    assert_eq!(crate::profile_bodies::key_of(&p), None);
    assert_eq!(s.body_key(&p, true).as_deref(), Some(BODY), "the file's serial");
    assert_eq!(rendered_camera(&mut s, id), "lc");
    let bodies = s.execute("profiles.bodies", &json!({})).unwrap();
    assert!(bodies["bodies"].as_array().unwrap().iter().any(|b| b["body"] == BODY && b["photos"] == 1), "{bodies}");
    // a render reads it in the background: a fresh session gets it once the read lands
    let mut fresh = Session::new();
    fresh.body_profiles.insert(BODY.into(), "lc".into());
    let id2 = browsed(&mut fresh, &path.to_string_lossy(), "");
    let p2 = fresh.catalog.photo(id2).unwrap().clone();
    let mut known = fresh.body_key(&p2, false);
    for _ in 0..200 {
        if known.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        known = fresh.body_key(&p2, false);
    }
    assert_eq!(known.as_deref(), Some(BODY));
    // imported: the serial is kept in the catalog from now on
    let opts = crate::import::ImportOptions { mode: crate::import::ImportMode::Add, ..Default::default() };
    let r = crate::import::import_with(&mut s, &[path.to_string_lossy().to_string()], &opts).unwrap();
    assert_eq!(r.imported, [id.0], "{r:?}");
    let p = s.catalog.photo(id).unwrap();
    assert!(!p.local);
    assert_eq!((p.meta.camera_serial.as_str(), p.develop.profile.camera.as_str()), ("653499300171", "lc"));
    // a file without one, or none at all: no body, no panic
    std::fs::write(dir.join("x.CR3"), b"not a raw").unwrap();
    assert_eq!(crate::profile_bodies::read_serial(&dir.join("x.CR3").to_string_lossy()), None);
    assert_eq!(crate::profile_bodies::read_serial(&dir.join("gone.CR3").to_string_lossy()), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first decode of a browsed raw reads its white through the body profile it renders with, other matrices than the
/// header's. Nothing of that profile is stored, so the record keeps the header's white and the pictures made before
/// the decode still have the look the loupe asks for.
#[test]
fn a_browsed_raws_decode_does_not_change_the_look_its_pictures_have() {
    let mut s = Session::new();
    s.media.file_loader = Some(std::sync::Arc::new(|_, _, _| {
        let info = lcc_pipeline::SourceInfo { raw: true, as_shot_temp: 5063.0, as_shot_tint: 15.0, ..Default::default() };
        Ok((lcc_raster::Rgb32f::new(24, 16), info))
    }));
    s.body_profiles.insert(BODY.into(), "lc".into());
    let with_profile = browsed(&mut s, "/nonexistent/IMG_0007.CR3", "653499300171");
    let plain = browsed(&mut s, "/nonexistent/IMG_0008.CR3", "653499300174");
    for id in [with_profile, plain] {
        s.apply_system(Op::SetAsShotWb { id, wb: Some((5147.0, 14.0)) }).unwrap();
        let settings = std::sync::Arc::new(s.catalog.photo(id).unwrap().camera_defaults());
        s.commit("As shot", Op::SetDevelop { id, settings, label: "As shot".into(), edited: None }).unwrap();
    }
    let before = s.placement_of(with_profile, true).unwrap().look;
    for id in [with_profile, plain] {
        s.source_now(id, crate::media::SourceLevel::Thumb).unwrap();
    }
    assert_eq!(s.catalog.photo(with_profile).unwrap().as_shot_wb, Some((5147.0, 14.0)));
    let after = s.placement_of(with_profile, true).unwrap().look;
    assert!(before.close_to(&after), "{before:?} vs {after:?}");
    // a raw with no profile of its body's decodes with its record's own colour: what the decode reads is recorded
    assert_eq!(s.catalog.photo(plain).unwrap().as_shot_wb, Some((5063.0, 15.0)));
}

/// A file is asked for its serial number only when a body of its camera has a default profile. The check in front of it
/// may let too many through, never too few.
#[test]
fn a_file_is_read_for_its_serial_only_when_a_default_could_apply() {
    let asked = |defaults: &[&str], model: &str, camera: &str| {
        let mut s = Session::new();
        for k in defaults {
            s.body_profiles.insert((*k).into(), "lc".into());
        }
        let id = browsed(&mut s, "/gone/_SA94454.ARW", "");
        let mut p = (**s.catalog.photo(id).unwrap()).clone();
        (p.meta.camera_model, p.meta.camera) = (model.into(), camera.into());
        // the adding above may have asked already, for the camera it had
        let before = s.file_serials.asked();
        let found = s.body_default(&p).is_some();
        (s.file_serials.asked() - before, found)
    };
    let sony = |defaults: &[&str]| asked(defaults, "ILCE-9", "Sony ILCE-9");
    assert_eq!(sony(&[]), (0, false), "no defaults at all");
    assert_eq!(sony(&["ILCE-9M2|55"]), (0, false), "another model whose name begins the same");
    assert_eq!(sony(&["ILCE|55"]), (0, false), "a name that is only the beginning of this one");
    assert_eq!(sony(&["Canon EOS R5 C|55", "|55", "ILCE-9"]), (0, false), "another camera, no camera, no body");
    assert_eq!(sony(&["ILCE-9|55"]), (1, false), "a body of this model: which one took it?");
    assert_eq!(sony(&["Sony ILCE-9|55"]), (1, false), "the same under the camera's whole name");
    assert_eq!(sony(&["ILCE-9|file:SA"]), (1, true), "a body known by its file names");
    assert_eq!(asked(&["Sony ILCE-9|55"], "", "Sony ILCE-9"), (1, false), "no model: the camera's name is it");
    assert_eq!(asked(&["ILCE-9|55"], "ILCE-9", ""), (1, false), "no camera name");
    assert_eq!(asked(&["ILCE-9|55"], "", ""), (0, false), "nothing known of the camera");
}

/// The list of camera bodies asks a file for its serial number only where that can say which body it is: not without a
/// camera model, and not where the maker note's number is known.
#[test]
fn a_file_is_not_read_for_a_serial_that_can_name_no_body() {
    let asked = |model: &str, maker_serial: &str| {
        let mut s = Session::new();
        let id = browsed(&mut s, "/gone/_SA94454.ARW", "");
        let mut p = (**s.catalog.photo(id).unwrap()).clone();
        (p.meta.camera_model, p.meta.camera, p.meta.maker_serial) = (model.into(), model.into(), maker_serial.into());
        let key = s.body_key(&p, false);
        (s.file_serials.asked(), key)
    };
    let by_name = Some("NIKON D500|file:SA".to_string());
    assert_eq!(asked("NIKON D500", ""), (1, by_name.clone()));
    assert_eq!(asked("NIKON D500", " "), (1, by_name.clone()), "a blank one is none");
    assert_eq!(asked("NIKON D500", "2000123"), (0, by_name), "it still tells no bodies apart");
    assert_eq!(asked("", ""), (0, None));
    assert_eq!(asked("", "2000123"), (0, None));
}

/// [`crate::profile_bodies::any_body_profile`] is true wherever [`crate::profile_bodies::body_profile`] finds one.
#[test]
fn no_default_is_lost_to_the_check_in_front_of_it() {
    use crate::profile_bodies::{any_body_profile, body_profile, key};
    let models = ["ILCE-9", "ILCE-9M2", "Sony ILCE-9", "SONY ILCE-9", " ILCE-9 ", "NIKON Z 9", "Nikon NIKON Z 9", "a|b", "ILCE", ""];
    let bodies = ["55", "file:SA", "x|y", ""];
    let mut found = 0;
    for kept in models {
        for kept_body in bodies {
            let map = std::collections::BTreeMap::from([(key(kept, kept_body), "lc".to_string())]);
            for model in models {
                for camera in models {
                    for body in bodies {
                        if body_profile(&map, &key(model, body), camera).is_some() {
                            found += 1;
                            assert!(any_body_profile(&map, model, camera), "{map:?} {model:?} {camera:?} {body:?}");
                        }
                    }
                }
            }
        }
    }
    assert!(found > 400, "{found}: the grid must have finds in it");
}

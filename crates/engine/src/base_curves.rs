//! The base curve folder: curve files a user puts in `base-curves` (see `docs/base-curve-format.md`).
//!
//! The folder is `$<PREFIX>_BASE_CURVES`, else `<config>/base-curves` (portable mode and `<PREFIX>_CONFIG_DIR`
//! apply, as for the camera profiles). Each `<stem>.json` is one curve with the id `base:<stem>`. The files are read
//! with a size bound, a damaged or hostile one is skipped with a warning, and the result is installed into
//! `lcc_develop::base_curve`'s library, which the pipeline reads. Two curves are bundled with the app ([`BUNDLED`]); a
//! file in the folder with the same name replaces the bundled one.

use lcc_develop::base_curve;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

/// Where base curve files are read from.
pub fn dir() -> Option<PathBuf> {
    lcc_brand::env_os("BASE_CURVES").map(PathBuf::from).or_else(|| crate::config::config_dir().map(|d| d.join("base-curves")))
}

/// The curves that ship with the app, as `(stem, file)`: **Linear** (the identity) and **Soft shoulder** (a gentle toe and
/// a shoulder with headroom above the sensor's white). They are ordinary curve files (`docs/base-curve-format.md`,
/// "Bundled curves"), installed before the folder's: a folder file with the same stem replaces them.
pub const BUNDLED: [(&str, &str); 2] =
    [("Linear", include_str!("../data/base-curves/linear.json")), ("Soft shoulder", include_str!("../data/base-curves/soft-shoulder.json"))];

/// The bundled curves as installed entries: `(id, curve, content hash)`.
pub fn bundled_curves() -> Vec<(String, base_curve::BaseCurve, u64)> {
    BUNDLED
        .iter()
        .filter_map(|(stem, text)| match base_curve::parse(text.as_bytes()) {
            Ok(c) => Some((base_curve::id_for(stem), c, base_curve::hash_bytes(text.as_bytes()))),
            Err(e) => {
                log::error!("bundled base curve {stem}: {e}");
                None
            }
        })
        .collect()
}

/// The bundled curves together with the folder's: a folder curve replaces the bundled one of its id; in id order.
pub fn with_bundled(mut folder: Vec<(String, base_curve::BaseCurve, u64)>) -> Vec<(String, base_curve::BaseCurve, u64)> {
    let mut all: Vec<_> = bundled_curves().into_iter().filter(|(id, _, _)| !folder.iter().any(|(f, _, _)| f == id)).collect();
    all.append(&mut folder);
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

/// What a scan of a folder found.
#[derive(Default)]
pub struct Scan {
    /// `(id, curve, content hash)` in file-name order.
    pub curves: Vec<(String, base_curve::BaseCurve, u64)>,
    /// One line per file that was skipped.
    pub warnings: Vec<String>,
}

/// Read every `*.json` file of folder `d`. A file is skipped (with a warning) when it is not a regular file, is
/// larger than [`base_curve::MAX_FILE`], is not a valid curve file, or has a name that cannot be an id.
pub fn scan_in(d: &Path) -> Scan {
    let mut out = Scan::default();
    let Ok(entries) = std::fs::read_dir(d) else { return out };
    let mut paths: Vec<PathBuf> =
        entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json"))).collect();
    paths.sort();
    for p in paths {
        let Some(stem) = p.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
        let shown = format!("{stem}.json");
        let id = base_curve::id_for(&stem);
        if !base_curve::is_valid_id(&id) {
            out.warnings.push(format!("{shown}: the name cannot be used as a base curve id"));
            continue;
        }
        if out.curves.iter().any(|(i, _, _)| *i == id) {
            out.warnings.push(format!("{shown}: another file has the same name"));
            continue;
        }
        let bytes = match crate::bounded_read::read_bounded(&p, base_curve::MAX_FILE) {
            Ok(b) => b,
            Err(e) => {
                out.warnings.push(format!("{shown}: {e}"));
                continue;
            }
        };
        match base_curve::parse(&bytes) {
            Ok(c) => out.curves.push((id, c, base_curve::hash_bytes(&bytes))),
            Err(e) => out.warnings.push(format!("{shown}: {e}")),
        }
    }
    out
}

fn last_warnings() -> &'static Mutex<Vec<String>> {
    static W: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    W.get_or_init(|| Mutex::new(Vec::new()))
}

/// Scan [`dir`] again and install what it holds (replacing the installed curves); returns the warnings.
pub fn refresh() -> Vec<String> {
    let scan = dir().map(|d| scan_in(&d)).unwrap_or_default();
    for w in &scan.warnings {
        log::warn!("ignoring base curve {w}");
    }
    if !scan.curves.is_empty() {
        log::info!("base curves: {} in the folder", scan.curves.len());
    }
    let warnings = scan.warnings.clone();
    base_curve::install_library(with_bundled(scan.curves));
    *last_warnings().lock().unwrap_or_else(PoisonError::into_inner) = scan.warnings;
    warnings
}

/// Install the folder's curves for this process (once; later calls do nothing, [`refresh`] rescans).
pub fn install_once() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        refresh();
    });
}

/// The warnings of the last scan.
pub fn warnings() -> Vec<String> {
    last_warnings().lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// One installed curve, for a selector.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub id: String,
    /// The file stem (the id without its prefix).
    pub stem: String,
    /// The file's own `name`, or the stem.
    pub name: String,
    /// Why this build cannot render it, if it cannot.
    pub unsupported: Option<&'static str>,
    /// The camera model the file says it is for (empty: any).
    pub camera: String,
    /// One of the curves that ship with the app (not replaced by a file of the same name).
    pub bundled: bool,
}

/// Whether the installed curve `id` with content hash `hash` is the bundled one of that id (not a folder file that
/// replaced it).
pub fn is_bundled(id: &str, hash: u64) -> bool {
    BUNDLED.iter().any(|(s, text)| base_curve::id_for(s) == id && base_curve::hash_bytes(text.as_bytes()) == hash)
}

/// The installed curves in id order.
pub fn list() -> Vec<Listed> {
    base_curve::library()
        .into_iter()
        .map(|e| {
            let stem = e.id.strip_prefix(base_curve::ID_PREFIX).unwrap_or(&e.id).to_string();
            let name = if e.curve.name.is_empty() { stem.clone() } else { e.curve.name.clone() };
            let bundled = is_bundled(&e.id, e.hash);
            Listed { id: e.id.clone(), stem, name, unsupported: e.curve.unsupported(), camera: e.curve.camera.clone(), bundled }
        })
        .collect()
}

/// Letters and digits of `s`, lower-cased: what camera names are compared by.
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Whether a curve made for `curve_camera` is for `photo_camera`: the same name ignoring case, spaces and punctuation,
/// or the photo's name is that with a maker in front (`Nikon Corporation Nikon Z 8` for `Nikon Z 8`). A curve with no
/// camera is for none in particular.
pub fn matches_camera(curve_camera: &str, photo_camera: &str) -> bool {
    let (c, p) = (squash(curve_camera), squash(photo_camera));
    !c.is_empty() && (p == c || p.ends_with(&c))
}

/// [`list`] with the curves for `camera` (the photo's camera model) first, each group in id order.
pub fn list_for(camera: &str) -> Vec<Listed> {
    let (mut first, rest): (Vec<Listed>, Vec<Listed>) = list().into_iter().partition(|l| matches_camera(&l.camera, camera));
    first.extend(rest);
    first
}

/// Tests that install curves into the shared library take this, one at a time.
#[cfg(test)]
pub(crate) static LIBRARY_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("base-curves-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("temp dir");
        d
    }

    fn good(mid: f64) -> String {
        json!({
            "format": "base-curve", "version": 1, "name": "synthetic",
            "curves": { "a": { "interpolation": "linear", "points": [[0, 0], [0.5, mid], [1, 1]] } },
            "apply": [ { "op": "curve", "curve": "a", "on": "luminance" } ]
        })
        .to_string()
    }

    #[test]
    fn a_missing_folder_is_empty_and_files_become_ids_in_name_order() {
        assert!(scan_in(Path::new("/definitely/not/here")).curves.is_empty());
        let d = tmp("scan");
        std::fs::write(d.join("b.json"), good(0.7)).expect("write");
        std::fs::write(d.join("A one.JSON"), good(0.6)).expect("write");
        std::fs::write(d.join("notes.txt"), "x").expect("write");
        let s = scan_in(&d);
        let ids: Vec<&str> = s.curves.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(ids, ["base:A one", "base:b"]);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_ne!(s.curves[0].2, s.curves[1].2, "content hashes differ");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn bad_files_are_skipped_with_a_warning_and_never_stop_the_scan() {
        let d = tmp("bad");
        std::fs::write(d.join("ok.json"), good(0.7)).expect("write");
        std::fs::write(d.join("garbage.json"), "{{{{").expect("write");
        std::fs::write(d.join("newer.json"), good(0.7).replace("\"version\":1", "\"version\":9")).expect("write");
        std::fs::write(d.join("big.json"), vec![b' '; base_curve::MAX_FILE as usize + 10]).expect("write");
        std::fs::create_dir_all(d.join("folder.json")).expect("dir named like a file");
        std::fs::write(d.join("a:b.json"), good(0.7)).ok(); // not creatable on Windows; the scan must cope either way
        let s = scan_in(&d);
        assert_eq!(s.curves.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["base:ok"]);
        assert!(s.warnings.len() >= 4, "{:?}", s.warnings);
        assert!(s.warnings.iter().any(|w| w.starts_with("garbage.json")));
        assert!(s.warnings.iter().any(|w| w.starts_with("newer.json") && w.contains("version")));
        assert!(s.warnings.iter().any(|w| w.starts_with("big.json")));
        assert!(s.warnings.iter().any(|w| w.starts_with("folder.json")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_selected_curve_that_is_not_installed_keeps_its_id() {
        // the setting is only an id: nothing about it depends on the folder
        let mut s = lcc_develop::DevelopSettings::default();
        s.profile.base_curve = "base:gone".into();
        let back = lcc_develop::DevelopSettings::from_json(&s.to_json()).expect("round trip");
        assert_eq!(back.profile.base_curve, "base:gone");
        assert!(base_curve::get("base:gone").is_none());
    }

    /// A Lightroom import never writes the field: `crs` maps Lightroom's own settings to ours and has no base curve.
    #[test]
    fn imports_from_lightroom_settings_never_name_a_base_curve() {
        let mut props = crate::crs::Props::new();
        for k in ["crs:Exposure2012", "crs:Contrast2012", "crs:Saturation", "crs:CameraProfile", "crs:Highlights2012"] {
            props.insert(k.into(), vec!["+0.5".into()]);
        }
        let partial = crate::crs::to_partial(&props, crate::crs::Target::Any);
        let text = partial.to_string();
        assert!(!text.contains("base_curve") && !text.contains("base:"), "{text}");
    }

    #[test]
    fn a_curve_matches_the_camera_it_names_and_the_selector_lists_those_first() {
        let _library = LIBRARY_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(matches_camera("Nikon Z 8", "NIKON Z 8"));
        assert!(matches_camera("NikonZ8", "Nikon Z 8"));
        assert!(matches_camera("Nikon Z 8", "NIKON CORPORATION NIKON Z 8"));
        assert!(!matches_camera("Nikon Z 8", "Nikon Z 7"));
        assert!(!matches_camera("Nikon D3", "Nikon D300"), "a name that only starts the other is not it");
        assert!(!matches_camera("Nikon Z 7", "Nikon Z 7II"));
        assert!(!matches_camera("", "Nikon Z 8"), "no camera: for none in particular");
        let doc = |camera: &str| {
            json!({
                "format": "base-curve", "version": 1, "camera": camera,
                "curves": { "a": { "interpolation": "linear", "points": [[0, 0], [1, 1]] } },
                "apply": [ { "op": "curve", "curve": "a", "on": "luminance" } ]
            })
            .to_string()
            .into_bytes()
        };
        let item = |id: &str, camera: &str| {
            let b = doc(camera);
            (id.to_string(), base_curve::parse(&b).expect("valid"), base_curve::hash_bytes(&b))
        };
        base_curve::install_library(vec![
            item("base:A-any", ""),
            item("base:B-other", "Other Maker X"),
            item("base:C-mine", "Test Maker Q 1"),
            item("base:D-mine", "TestMaker Q1"),
        ]);
        let ids: Vec<String> = list_for("TEST MAKER CORPORATION Test Maker Q 1").into_iter().map(|l| l.id).collect();
        assert_eq!(ids, ["base:C-mine", "base:D-mine", "base:A-any", "base:B-other"]);
        let all: Vec<String> = list_for("").into_iter().map(|l| l.id).collect();
        assert_eq!(all, ["base:A-any", "base:B-other", "base:C-mine", "base:D-mine"], "no camera: id order");
        base_curve::install_library(vec![]);
    }

    /// The two curves that ship with the app are valid files with the ids and names the selector shows.
    #[test]
    fn the_bundled_curves_are_valid_and_named() {
        let b = bundled_curves();
        assert_eq!(b.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["base:Linear", "base:Soft shoulder"], "both parse");
        for (id, c, _) in &b {
            assert!(base_curve::is_valid_id(id) && c.unsupported().is_none() && c.camera.is_empty(), "{id}");
        }
        assert_eq!(b[0].1.name, "Linear");
        assert_eq!(b[1].1.name, "Soft shoulder");
    }

    /// Linear is the identity; Soft shoulder is `y = S(G v) / S(G V)` with `S(u) = u^n / (u^n + 1)`, n = 1.5, G = 4.5 and
    /// V = 3 (docs/base-curve-format.md, "Bundled curves"): 33 points at x = (i / 32)^2, the input gain 1 / V, the roll-off
    /// extension, no channel share; and it is monotone, 0 to 1, with mid-grey (0.18) about 0.43.
    #[test]
    fn the_bundled_curves_are_what_the_documentation_says() {
        let doc = |stem: &str| -> serde_json::Value {
            let text = BUNDLED.iter().find(|(s, _)| *s == stem).expect("bundled").1;
            serde_json::from_str(text).expect("json")
        };
        let lin = doc("Linear");
        assert_eq!(lin["curves"]["a"]["interpolation"], "linear");
        assert_eq!(lin["curves"]["a"]["points"], json!([[0, 0], [1, 1]]));
        assert!(lin.get("input").is_none() && lin.get("channel_share").is_none(), "no gain, no per-channel share");

        let soft = doc("Soft shoulder");
        let (n, g, v) = (1.5f64, 4.5f64, 3.0f64);
        let s = |u: f64| u.powf(n) / (u.powf(n) + 1.0);
        let formula = |vv: f64| s(g * vv) / s(g * v);
        assert_eq!(soft["curves"]["a"]["interpolation"], "monotone-cubic");
        assert_eq!(soft["extension"], "rolloff");
        assert!(soft.get("channel_share").is_none());
        assert!((soft["input"]["gain"].as_f64().expect("gain") - 1.0 / v).abs() < 1e-6, "input gain 1 / V");
        let pts = soft["curves"]["a"]["points"].as_array().expect("points");
        assert_eq!(pts.len(), 33);
        let mut prev = (-1.0f64, -1.0f64);
        for (i, p) in pts.iter().enumerate() {
            let (x, y) = (p[0].as_f64().expect("x"), p[1].as_f64().expect("y"));
            let want_x = (i as f64 / 32.0).powi(2);
            assert!((x - want_x).abs() < 1e-6, "x of point {i}: {x} vs {want_x}");
            assert!((y - formula(v * want_x)).abs() < 1e-6, "y of point {i}: {y} vs {}", formula(v * want_x));
            assert!(x > prev.0 && y >= prev.1, "monotone at point {i}");
            prev = (x, y);
        }
        assert_eq!(pts[0], json!([0.0, 0.0]));
        assert!((pts[32][1].as_f64().expect("y") - 1.0).abs() < 1e-6 && pts[32][0].as_f64() == Some(1.0));
        // mid-grey lands about where the default raw rendering puts it, and 3x the sensor's white is 1
        assert!((formula(0.18) - 0.43).abs() < 0.005, "{}", formula(0.18));
        assert!((formula(3.0) - 1.0).abs() < 1e-12);
    }

    /// A file in the folder with a bundled curve's name replaces it (and is not listed as built in); the others stay, in id
    /// order; a bundled curve is built in only while its own content is installed.
    #[test]
    fn a_folder_file_with_a_bundled_name_replaces_it() {
        let d = tmp("override");
        std::fs::write(d.join("Linear.json"), good(0.7)).expect("write");
        std::fs::write(d.join("Alpha.json"), good(0.6)).expect("write");
        let folder = scan_in(&d).curves;
        let all = with_bundled(folder);
        assert_eq!(all.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["base:Alpha", "base:Linear", "base:Soft shoulder"]);
        let hash_of = |id: &str| all.iter().find(|c| c.0 == id).map(|c| c.2).expect("installed");
        assert!(!is_bundled("base:Linear", hash_of("base:Linear")), "the folder's Linear is the person's");
        assert_eq!(all.iter().find(|c| c.0 == "base:Linear").map(|c| c.1.name.as_str()), Some("synthetic"));
        assert!(is_bundled("base:Soft shoulder", hash_of("base:Soft shoulder")));
        assert!(!is_bundled("base:Alpha", hash_of("base:Alpha")));
        // an empty folder: just the two that ship with the app, both built in
        let none = with_bundled(vec![]);
        assert_eq!(none.len(), 2);
        assert!(none.iter().all(|c| is_bundled(&c.0, c.2)));
        let _ = std::fs::remove_dir_all(&d);
    }
}

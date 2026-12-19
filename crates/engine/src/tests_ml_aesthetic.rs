//! The AI aesthetic score in the session (issue #488): scoring from the index, sorting and filtering by it, fitting
//! it to the user's ratings, and what a broken head file does.

use std::path::{Path, PathBuf};

use lcc_catalog::{Filter, Sort, SortKey};
use lcc_ml::{Config, Ctx, Encoder, JobError, ModelManifest, Preference, RgbImage};

use super::*;

/// A stand-in for CLIP whose image embedding is how bright the picture is (`[l, 1 - l, 0.1, 0.1]`), and whose text
/// embedding of a good caption points at bright, of a bad one at dark: the prompts head likes bright photos.
struct BrightEncoder(ModelManifest);

impl Encoder for BrightEncoder {
    fn manifest(&self) -> &ModelManifest {
        &self.0
    }
    fn encode_images(&self, batch: &[RgbImage], _ctx: &Ctx) -> Result<Vec<Vec<f32>>, JobError> {
        Ok(batch
            .iter()
            .map(|img| {
                let l = img.rgb.iter().map(|&v| f32::from(v)).sum::<f32>() / (img.rgb.len().max(1) as f32 * 255.0);
                vec![l, 1.0 - l, 0.1, 0.1]
            })
            .collect())
    }
    fn encode_text(&self, text: &str, _ctx: &Ctx) -> Result<Vec<f32>, JobError> {
        if aesthetic::PROMPTS.iter().any(|(g, _)| *g == text) {
            Ok(vec![1.0, 0.0, 0.0, 0.0])
        } else if aesthetic::PROMPTS.iter().any(|(_, b)| *b == text) {
            Ok(vec![0.0, 1.0, 0.0, 0.0])
        } else {
            Ok(vec![0.0, 0.0, 1.0, 0.0])
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-aesthetic-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A flat grey picture of brightness `v` (a little texture so it isn't a solid fill).
fn write_png(path: &Path, v: u8) {
    let (w, h) = (24usize, 16usize);
    let mut data = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let g = v.saturating_add(((x + y) % 3) as u8);
            data.push([g, g, g, 255]);
        }
    }
    let out = lcc_raster::Rgba8 { width: w, height: h, data };
    let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&out), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A library of photos `p00.png`… of brightness `shades`, the synthetic CLIP installed and [`BrightEncoder`] standing
/// in for it.
fn session_with(tag: &str, shades: &[u8]) -> (Session, PathBuf) {
    // (the scores are made by the background pump, which would pause for another test's screen)
    crate::sched::dont_wait_for_other_screens();
    let d = temp_dir(tag);
    let models_dir = d.join("ml-models");
    let src = d.join("clip-src");
    lcc_ml::Clip::write_synthetic_dir(&src, "test-clip").unwrap();
    let mut s = Session::new().with_fs();
    s.ml_models_dir = Some(models_dir.clone());
    s.open_library(d.join("lib"), false).unwrap();
    let paths: Vec<String> = shades
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let p = d.join("photos").join(format!("p{i:02}.png"));
            write_png(&p, *v);
            p.to_string_lossy().to_string()
        })
        .collect();
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    s.execute("ml.models.install", &json!({"path": src.to_string_lossy(), "acknowledged": true})).unwrap();
    s.ml_queue_with(Config { preference: Preference::Cpu, ..Config::default() }, Box::new(|| Err("cpu test".into())));
    let manifest = ModelManifest::read_dir(&models_dir.join("test-clip")).unwrap();
    s.ml.encoder = Some((manifest.tag(), Arc::new(BrightEncoder(manifest))));
    (s, models_dir)
}

fn id_of(s: &Session, i: usize) -> PhotoId {
    let name = format!("p{i:02}.png");
    s.catalog.photos().find(|p| p.file_name == name).unwrap().id
}

fn score_of(s: &Session, i: usize) -> Option<f32> {
    s.catalog.photo(id_of(s, i)).and_then(|p| p.analysis).and_then(|a| a.ai_aesthetic)
}

#[test]
fn photos_are_scored_from_the_index_and_sort_and_filter_by_it() {
    let (mut s, _) = session_with("score", &[40, 220, 130]);
    let undo_before = s.undo.len();
    let r = s.execute("ml.aesthetic.score", &json!({"wait": true})).unwrap();
    assert_eq!(r["done"], true, "{r}");
    assert_eq!(r["scored"], 3, "{r}");
    assert_eq!(r["notIndexed"], 0, "{r}");
    assert_eq!(r["head"]["origin"], "prompts", "{r}");
    let (dark, bright, mid) = (score_of(&s, 0).unwrap(), score_of(&s, 1).unwrap(), score_of(&s, 2).unwrap());
    assert!(bright > mid && mid > dark, "the prompts head likes bright photos: {dark} {mid} {bright}");
    assert!([dark, mid, bright].iter().all(|v| (1.0..=10.0).contains(v)));
    assert_eq!(s.undo.len(), undo_before, "scores are derived data: no undo step");

    // the grid sorts by it, best first…
    let order = s.catalog.query(&Filter::default(), &Sort { key: SortKey::AiAesthetic, ascending: false, ..Default::default() });
    assert_eq!(order, vec![id_of(&s, 1), id_of(&s, 2), id_of(&s, 0)]);
    // …and a smart-album rule filters by it
    let rules: lcc_catalog::RuleSet =
        serde_json::from_value(json!({"match": "all", "rules": [{"field": "aiAesthetic", "op": "gte", "value": mid}]})).unwrap();
    let kept = s.catalog.photos().filter(|p| rules.matches(p, &s.catalog)).count();
    assert_eq!(kept, 2);

    // named photos get their scores back
    let r = s.execute("ml.aesthetic.score", &json!({"ids": [id_of(&s, 1).0]})).unwrap();
    assert_eq!(r["scores"][0]["id"], id_of(&s, 1).0, "{r}");
    assert_eq!(r["changed"], 0, "an unchanged score isn't rewritten: {r}");
    let st = s.execute("ml.aesthetic.status", &json!({})).unwrap();
    assert_eq!(st["scoredPhotos"], 3, "{st}");
    assert_eq!(st["head"]["origin"], "prompts", "{st}");
}

#[test]
fn the_pump_scores_photos_as_they_are_indexed() {
    let (mut s, _) = session_with("pump", &[60, 200]);
    s.execute("ml.index", &json!({"wait": true})).unwrap();
    // the first pump queues the prompts head; later ones score the indexed photos
    let mut scored = 0;
    for _ in 0..2000 {
        let r = s.execute("ml.pump", &json!({})).unwrap();
        scored += r["aestheticScored"].as_u64().unwrap_or(0);
        if scored >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(scored, 2);
    assert!(score_of(&s, 1).unwrap() > score_of(&s, 0).unwrap());
}

#[test]
fn fitting_to_ratings_learns_the_users_taste_and_clearing_goes_back() {
    // 30 photos, dark to bright; the user likes them dark (the prompts head likes them bright)
    let shades: Vec<u8> = (0..30).map(|i| 20 + i * 7).collect();
    let (mut s, models) = session_with("fit", &shades);
    let few = s.execute("ml.aesthetic.fit", &json!({})).unwrap_err().to_string();
    assert!(few.contains("at least 20"), "{few}");
    for i in 0..30 {
        let stars = 5 - (i / 6) as u8; // darkest six: 5 stars … brightest six: 1 star
        s.execute("photo.rate", &json!({"ids": [id_of(&s, i).0], "rating": stars})).unwrap();
    }
    s.execute("ml.aesthetic.score", &json!({"wait": true})).unwrap();
    assert!(score_of(&s, 29).unwrap() > score_of(&s, 0).unwrap(), "before the fit, bright wins");

    let r = s.execute("ml.aesthetic.fit", &json!({"wait": true})).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["photos"], 30, "{r}");
    let report = &r["report"];
    assert!(report["holdoutSpearman"].as_f64().unwrap() > 0.5, "{r}");
    assert!(report["priorSpearman"].as_f64().unwrap() < 0.0, "the prompts head disagreed with these ratings: {r}");
    let path = models.join("aesthetic-test-clip.json");
    assert!(path.is_file());
    assert!(s.activity.list().iter().all(|t| t.kind != ROW_KIND), "the row goes when the fit is done");

    // every photo is rescored with the fitted head on the next pump
    s.execute("ml.pump", &json!({})).unwrap();
    assert!(score_of(&s, 0).unwrap() > score_of(&s, 29).unwrap(), "after the fit, dark wins");
    let st = s.execute("ml.aesthetic.status", &json!({})).unwrap();
    assert_eq!(st["head"]["origin"], "fitted", "{st}");
    assert_eq!(st["ratedPhotos"], 30, "{st}");

    let r = s.execute("ml.aesthetic.clear", &json!({})).unwrap();
    assert_eq!(r["removed"], true, "{r}");
    assert!(!path.exists());
    s.execute("ml.pump", &json!({})).unwrap();
    assert!(score_of(&s, 29).unwrap() > score_of(&s, 0).unwrap(), "back to the prompts head");
    assert_eq!(s.execute("ml.aesthetic.clear", &json!({})).unwrap()["removed"], false);
}

#[test]
fn a_broken_or_foreign_head_file_is_not_used() {
    let (mut s, models) = session_with("broken", &[40, 220]);
    let path = models.join("aesthetic-test-clip.json");
    std::fs::write(&path, b"{not json").unwrap();
    let r = s.execute("ml.aesthetic.score", &json!({"wait": true})).unwrap();
    assert_eq!(r["head"]["origin"], "prompts", "{r}");
    // a head made for another model
    let (mut s, models) = session_with("foreign", &[40, 220]);
    let other = Head::from_prompts("another-model@0", &[vec![0.0, 1.0, 0.0, 0.0]], &[vec![1.0, 0.0, 0.0, 0.0]]).unwrap();
    std::fs::write(models.join("aesthetic-test-clip.json"), other.to_json().unwrap()).unwrap();
    let r = s.execute("ml.aesthetic.score", &json!({"wait": true})).unwrap();
    assert_eq!(r["head"]["origin"], "prompts", "{r}");
    assert!(score_of(&s, 1).unwrap() > score_of(&s, 0).unwrap());
    // hostile arguments are errors, not panics
    for bad in [json!({"ids": "x"}), json!({"ids": [-1]}), json!({"ids": [1.5]})] {
        assert!(s.execute("ml.aesthetic.score", &bad).is_err(), "{bad}");
    }
    assert!(s.execute("ml.aesthetic.score", &json!({"ids": [999_999]})).map_or(true, |r| r["scored"] == 0));
}

#[test]
fn without_a_model_the_commands_say_how_to_get_one() {
    let d = temp_dir("nomodel");
    let mut s = Session::new().with_fs();
    s.ml_models_dir = Some(d.join("ml-models"));
    s.open_library(d.join("lib"), false).unwrap();
    let err = s.execute("ml.aesthetic.score", &json!({})).unwrap_err();
    assert!(matches!(err, EngineError::ModelMissing { .. }), "{err}");
    let st = s.execute("ml.aesthetic.status", &json!({})).unwrap();
    assert_eq!(st["head"]["available"], false, "{st}");
    assert_eq!(st["modelInstalled"], false, "{st}");
}

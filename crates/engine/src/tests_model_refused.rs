//! An installed AI model whose files are refused is told to the user, once, with the folder to
//! fix ([`crate::notice::Notice::ModelRefused`]).

use std::path::Path;

use crate::Session;
use crate::notice::{Notice, Refusal, RefusedModel};

fn refused(s: &mut Session) -> Vec<(RefusedModel, String, String)> {
    s.take_notices()
        .into_iter()
        .filter_map(|n| match n {
            Notice::ModelRefused { model, why, folder } => Some((model, why, folder)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_refusal_is_told_once_and_again_only_when_it_changes() {
    let r = Refusal::default();
    assert!(r.take_untold().is_none() && r.why().is_none());
    r.set(RefusedModel::Depth, "bad shape", Path::new("/m/depth"));
    assert_eq!(r.why().as_deref(), Some("bad shape"));
    assert!(r.take_untold().is_some());
    r.set(RefusedModel::Depth, "bad shape", Path::new("/m/depth"));
    assert!(r.take_untold().is_none(), "the same refusal, at the next photo");
    r.set(RefusedModel::Depth, "truncated", Path::new("/m/depth"));
    assert!(r.take_untold().is_some(), "another reason");
    r.set(RefusedModel::Depth, "truncated", Path::new("/other"));
    assert!(r.take_untold().is_some(), "another folder");
    // the folder's path is said once, by the notice, not again inside the reason
    let folder = Path::new("models").join("depth");
    r.set(RefusedModel::Depth, &format!("{}: not weights", folder.join("model.safetensors").display()), &folder);
    assert_eq!(r.why().as_deref(), Some("model.safetensors: not weights"));
    r.clear();
    assert!(r.why().is_none() && r.take_untold().is_none());
    r.set(RefusedModel::Depth, "truncated", Path::new("/other"));
    assert!(r.take_untold().is_some(), "it loaded in between");
}

#[test]
fn each_refusal_says_what_stops_working_and_names_the_folder() {
    for (model, lost) in [
        (RefusedModel::Subject, "Subject and Background masks"),
        (RefusedModel::Depth, "Depth Range masks select nothing"),
        (RefusedModel::Scene, "built-in photo analysis"),
        (RefusedModel::Search, "AI search"),
    ] {
        let text = Notice::ModelRefused { model, why: "the reason".into(), folder: "/the/folder".into() }.english();
        for part in [lost, "the reason", "/the/folder", "If its files are damaged", "AI Models"] {
            assert!(text.contains(part), "{model:?}: {part:?} is missing from {text}");
        }
    }
}

#[test]
fn a_damaged_search_model_is_told_even_when_only_the_background_asked() {
    let d = std::env::temp_dir().join(format!("lcc-refused-search-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let (src, models) = (d.join("synthetic-src"), d.join("ml-models"));
    lcc_ml::Clip::write_synthetic_dir(&src, "test-clip").unwrap();
    let mut s = Session::new().with_fs();
    s.ml_models_dir = Some(models.clone());
    s.open_library(d.join("lib"), false).unwrap();
    s.execute("ml.models.install", &serde_json::json!({"path": src.to_string_lossy(), "acknowledged": true})).unwrap();
    let weights = models.join("test-clip").join("model.safetensors");
    std::fs::write(&weights, b"not weights").unwrap();
    assert!(s.ensure_encoder_for_test().is_err());
    let told = refused(&mut s);
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told.first().map(|t| (t.0, t.2.clone())), Some((RefusedModel::Search, models.join("test-clip").display().to_string())));
    assert!(s.ensure_encoder_for_test().is_err());
    assert!(refused(&mut s).is_empty(), "told once, not at every retry");
    let _ = std::fs::remove_dir_all(&d);
}

/// The Subject and sky models are loaded on a render's first use, through the engine's own installers.
#[cfg(feature = "sam")]
#[test]
fn damaged_subject_and_sky_models_are_told_and_the_render_goes_on() {
    use lcc_develop::{DevelopSettings, Mask, MaskComponent, MaskShape};

    let _models = crate::tests_model_keys::Models::take();
    let d = std::env::temp_dir().join(format!("lcc-refused-masks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let (subject, scene) = (d.join("subject"), d.join("scene"));
    for dir in [&subject, &scene] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("config.json"), b"{}").unwrap();
        std::fs::write(dir.join("model.safetensors"), b"not weights").unwrap();
    }
    let mut s = Session::new();
    s.segmenter.subject.dir = Some(subject.clone());
    s.segmenter.subject.sync(&s.activity);
    s.segmenter.scene.sync(Some(scene.clone()), &s.activity);
    let mut settings = DevelopSettings::default();
    for (id, shape) in [(1, MaskShape::Subject), (2, MaskShape::Sky)] {
        settings.masks.push(Mask {
            id,
            components: vec![MaskComponent { anchor: None, name: None, op: Default::default(), invert: false, shape }],
            ..Default::default()
        });
    }
    let mut src = lcc_raster::Rgb32f::new(61, 47);
    src.data.fill([0.2, 0.3, 0.4]);
    let _ = lcc_pipeline::auto_mask::for_source(&src, &lcc_pipeline::SourceInfo::default(), &settings);
    let mut told: Vec<(RefusedModel, String)> = refused(&mut s).into_iter().map(|t| (t.0, t.2)).collect();
    told.sort_by_key(|t| t.1.clone());
    assert_eq!(told, [(RefusedModel::Scene, scene.display().to_string()), (RefusedModel::Subject, subject.display().to_string())]);
    let status = s.segmenter.model_status();
    let problem = |id: &str| status.iter().find(|m| m.id == id).is_some_and(|m| m.problem.is_some());
    assert!(problem("subject"), "Settings keeps saying why");
    let _ = std::fs::remove_dir_all(&d);
}

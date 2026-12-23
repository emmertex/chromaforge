//! What an export lets out of the library, for every kind of file it writes: an Original's
//! sidecar and a raw DNG follow the Metadata choice and the keywords' "include on export" option
//! as a rendered file does (FX-137), a web gallery's `{keywords}` token too (FX-141), and Remove
//! Person Info leaves out person keywords (FX-142).

use lcc_catalog::keywords::KeywordInfo;
use lcc_catalog::{Op, PhotoId};
use serde_json::json;

use crate::Session;
use crate::export::{ExportFormat, ExportOptions, MetadataPolicy, export_photo};
use crate::tests_xmp::{synthetic_dng_with, temp_dir};

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

fn jpeg() -> Vec<u8> {
    let pixels = [96u8; 12];
    let image = lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&pixels));
    lcc_codecs::encode_jpeg(&image, 90, lcc_codecs::ChromaSubsampling::S444, &Default::default()).unwrap()
}

fn import(s: &mut Session, path: &std::path::Path) -> PhotoId {
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    s.catalog.photos().find(|p| p.file_name == path.file_name().unwrap().to_string_lossy()).map(|p| p.id).unwrap()
}

/// `secretkw` marked "don't include on export", `publickw`, a person keyword `Alice` (under
/// `People`), a title, a caption, a copyright and a rating on photo `id`.
fn private_metadata(s: &mut Session, id: PhotoId) {
    s.catalog
        .apply(Op::SetKeyword { path: "secretkw".into(), info: Some(KeywordInfo { include_on_export: false, ..KeywordInfo::default() }) })
        .unwrap();
    s.catalog.apply(Op::SetKeyword { path: "People|Alice".into(), info: Some(KeywordInfo { person: true, ..KeywordInfo::default() }) }).unwrap();
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.keywords = vec!["secretkw".into(), "publickw".into(), "People|Alice".into()];
    meta.title = "KwSecretTitle".into();
    meta.caption = "KwPrivateCaption".into();
    meta.copyright = "KwCopyright".into();
    s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    s.catalog.apply(Op::SetRating { id, rating: 4 }).unwrap();
}

/// FX-137: an Original's `.xmp` sidecar follows the Metadata choice and the keyword flags (the
/// review's PoC `poc_original_sidecar_follows_metadata_policy_and_keyword_flags`); the edits go
/// under every choice, since carrying them is what the sidecar is for.
#[test]
fn an_originals_sidecar_follows_the_metadata_choice_and_keyword_flags() {
    let dir = temp_dir("kw-original");
    let src = dir.join("IMG_1.jpg");
    std::fs::write(&src, jpeg()).unwrap();
    let mut s = Session::new().with_fs();
    let id = import(&mut s, &src);
    private_metadata(&mut s, id);
    let sidecar = |s: &mut Session, o: &ExportOptions| -> Vec<u8> {
        let e = export_photo(s, id, o, 1).unwrap();
        assert_eq!(e.sidecars.len(), 1);
        e.sidecars[0].1.clone()
    };
    for policy in [MetadataPolicy::None, MetadataPolicy::Copyright, MetadataPolicy::CopyrightContact] {
        let x = sidecar(&mut s, &ExportOptions { format: ExportFormat::Original, metadata: policy, ..Default::default() });
        for leak in ["secretkw", "publickw", "KwSecretTitle", "KwPrivateCaption", "xmp:Rating"] {
            assert!(!contains(&x, leak), "{policy:?}: the sidecar holds {leak}");
        }
        assert!(contains(&x, "lc:settings") && contains(&x, "exposure"), "{policy:?}: the edits go with the original");
        assert_eq!(contains(&x, "KwCopyright"), policy != MetadataPolicy::None, "{policy:?}: copyright as chosen");
    }
    // All: everything but the keyword left out of export
    let x = sidecar(&mut s, &ExportOptions { format: ExportFormat::Original, ..Default::default() });
    assert!(!contains(&x, "secretkw"), "the keyword marked not-for-export");
    for kept in ["publickw", "Alice", "KwSecretTitle", "KwPrivateCaption", "KwCopyright", "lc:settings"] {
        assert!(contains(&x, kept), "All keeps {kept}");
    }
    // Remove Person Info (FX-142): the person keyword, and its containing keyword, stay out
    let x = sidecar(&mut s, &ExportOptions { format: ExportFormat::Original, remove_person_info: true, ..Default::default() });
    assert!(!contains(&x, "Alice") && !contains(&x, "People"), "person keywords removed");
    assert!(contains(&x, "publickw"));
}

/// FX-137: a raw exported as DNG embeds the same packet (the review's PoC
/// `poc_dng_export_follows_metadata_policy_and_keyword_flags`).
#[test]
fn a_dng_export_follows_the_metadata_choice_and_keyword_flags() {
    let dir = temp_dir("kw-dng");
    let src = dir.join("Shot.dng");
    std::fs::write(&src, synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    let id = import(&mut s, &src);
    private_metadata(&mut s, id);
    let e = export_photo(&mut s, id, &ExportOptions { format: ExportFormat::Dng, metadata: MetadataPolicy::None, ..Default::default() }, 1).unwrap();
    for leak in ["secretkw", "publickw", "KwSecretTitle", "KwPrivateCaption", "KwCopyright"] {
        assert!(!contains(&e.contents().unwrap(), leak), "metadata None: the DNG holds {leak}");
    }
    assert!(contains(&e.contents().unwrap(), "lc:settings"), "the edits are embedded");
    let e = export_photo(&mut s, id, &ExportOptions { format: ExportFormat::Dng, ..Default::default() }, 1).unwrap();
    assert!(
        !contains(&e.contents().unwrap(), "secretkw")
            && contains(&e.contents().unwrap(), "publickw")
            && contains(&e.contents().unwrap(), "KwPrivateCaption"),
        "All, without the excluded keyword"
    );
}

/// FX-141: the web gallery's `{keywords}` token lists what an exported file would (the review's
/// PoC `poc_web_gallery_keywords_token_follows_keyword_flags`).
#[test]
fn the_web_gallery_keywords_token_follows_the_keyword_flags() {
    let dir = temp_dir("kw-web");
    let mut s = Session::with_demo();
    s.remote.connections_path = Some(dir.join("connections.json"));
    let id = s.visible_cloned()[0];
    private_metadata(&mut s, id);
    let v = s.execute("web.preview", &json!({"ids": [id.0], "settings": {"imageInfo": {"title": "{keywords}", "caption": "{keywords}"}}})).unwrap();
    let text = v["files"].to_string();
    assert!(text.contains("publickw"), "sanity: the token is rendered");
    assert!(!text.contains("secretkw"), "the page publishes a keyword marked not-for-export");
}

/// FX-142: Remove Person Info in rendered files, in params and presets, and from a Lightroom
/// preset's `removeFaceMetadata`.
#[test]
fn remove_person_info_leaves_out_person_keywords() {
    let mut s = Session::with_demo();
    let id = s.visible_cloned()[0];
    private_metadata(&mut s, id);
    let keywords = |s: &mut Session, o: &ExportOptions| lcc_meta::extract(&export_photo(s, id, o, 1).unwrap().into_contents().unwrap()).keywords;
    let all = keywords(&mut s, &ExportOptions::default());
    assert!(all.iter().any(|k| k == "Alice") && all.iter().any(|k| k == "People"), "{all:?}");
    let o = ExportOptions::from_params(&json!({"removePersonInfo": true})).unwrap();
    assert!(o.remove_person_info);
    assert_eq!(o.to_json()["removePersonInfo"], json!(true), "saved with a preset");
    assert!(ExportOptions::default().to_json().get("removePersonInfo").is_none(), "only written when on");
    let without = keywords(&mut s, &o);
    assert!(!without.iter().any(|k| k == "Alice" || k == "People"), "{without:?}");
    assert!(without.iter().any(|k| k == "publickw"));
    assert!(ExportOptions::from_params(&json!({"removePersonInfo": "yes"})).is_err(), "a boolean");
    // a person keyword that another keyword contains brings no containing keyword of its own;
    // a containing keyword the photo carries itself still goes
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.keywords.push("People".into());
    s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    let k = keywords(&mut s, &o);
    assert!(k.iter().any(|k| k == "People") && !k.iter().any(|k| k == "Alice"), "{k:?}");
    // Lightroom's preset option
    let (on, _) = crate::cmd::export_preset_files::lr_export_params(&lua(true));
    assert_eq!(on.get("removePersonInfo"), Some(&json!(true)));
    let (off, unmapped) = crate::cmd::export_preset_files::lr_export_params(&lua(false));
    assert!(off.get("removePersonInfo").is_none());
    assert!(unmapped.iter().any(|u| u.contains("face regions")), "{unmapped:?}");
}

fn lua(remove: bool) -> crate::preset_import::Lua {
    let text = format!("s = {{ value = {{ format = \"JPEG\", removeFaceMetadata = {remove} }} }}");
    crate::preset_import::parse_lua(&text).unwrap().get("value").unwrap().clone()
}

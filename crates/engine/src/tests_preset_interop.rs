//! Metadata and export presets: Lightroom Classic `.lrtemplate` and XMP template import, our own
//! `.lcmeta` / `.lcexport` files, rename, apply to a selection, and exported files carrying the
//! preset's metadata. Every preset file is written by the test itself (no fixtures).

use serde_json::{Value, json};

use crate::Session;
use crate::cmd::{export_preset_files, metadata_files};
use crate::export::{ExportOptions, export_photo};
use crate::tests_xmp::temp_dir;

/// A Lightroom Classic metadata preset as the person's file would hold it (written here).
const LR_METADATA: &str = r#"s = {
	id = "6E1B0C55-0000-0000-0000-000000000001",
	internalName = "Studio Rights",
	title = "Studio Rights",
	type = "Metadata",
	value = {
		["com.adobe.copyright"] = "© 2026 Ann Lee",
		["com.adobe.copyrightState"] = "copyrighted",
		["com.adobe.rightsUsageTerms"] = "Editorial use only",
		["com.adobe.copyrightInfoUrl"] = "https://example.org/rights",
		["com.adobe.creator"] = "Ann Lee",
		["com.adobe.creatorJobTitle"] = "Photographer",
		["com.adobe.creatorAddress"] = "1 Harbour Road",
		["com.adobe.creatorCity"] = "Hobart",
		["com.adobe.creatorState"] = "TAS",
		["com.adobe.creatorZip"] = 7000,
		["com.adobe.creatorCountry"] = "Australia",
		["com.adobe.creatorWorkPhone"] = "+61 3 0000 0000",
		["com.adobe.creatorWorkEmail"] = "ann@example.org",
		["com.adobe.creatorWorkWebsite"] = "https://example.org",
		["com.adobe.headline"] = "Studio day",
		["com.adobe.descriptionWriter"] = "Ann Lee",
		["com.adobe.iptcCategory"] = "ACE",
		["com.adobe.iptcOtherCategories"] = "Portraits, Studio",
		["com.adobe.iptcSubjectCode"] = "01000000; 13000000",
		["com.adobe.intellectualGenre"] = "Not here",
		["com.example.plugin.field"] = "x",
	},
	version = 0,
}
"#;

/// A Lightroom Classic export preset (written here).
fn lr_export(folder: &str) -> String {
    format!(
        r#"s = {{
	id = "6E1B0C55-0000-0000-0000-000000000002",
	internalName = "Client JPEG",
	title = "Client JPEG",
	type = "export",
	value = {{
		exportServiceProvider = "com.adobe.ag.export.file",
		export_destinationType = "specificFolder",
		export_destinationPathPrefix = "{folder}",
		export_useSubfolder = true,
		export_destinationPathSuffix = "Client",
		export_collisionHandling = "rename",
		LR_format = "JPEG",
		LR_jpeg_quality = 0.8,
		LR_jpeg_useLimitSize = true,
		LR_jpeg_limitSize = 500,
		LR_export_colorSpace = "sRGB",
		LR_size_doConstrain = true,
		LR_size_resizeType = "longEdge",
		LR_size_maxWidth = 48,
		LR_size_maxHeight = 48,
		LR_size_units = "pixels",
		LR_size_resolution = 300,
		LR_size_resolutionUnits = "inch",
		LR_size_doNotEnlarge = true,
		LR_outputSharpeningOn = true,
		LR_outputSharpeningMedia = "screen",
		LR_outputSharpeningLevel = 1,
		LR_embeddedMetadataOption = "copyrightAndContactOnly",
		LR_removeLocationMetadata = true,
		LR_renamingTokensOn = true,
		LR_tokens = "{{{{custom_token}}}}-{{{{naming_sequenceNumber_2Digits}}}}{{{{unknown_thing}}}}",
		LR_tokenCustomString = "Client",
		LR_initialSequenceNumber = 1,
		LR_useWatermark = true,
	}},
	version = 0,
}}
"#,
        folder = folder.replace('\\', "\\\\")
    )
}

fn write(path: &std::path::Path, text: &str) -> String {
    std::fs::write(path, text).unwrap();
    path.to_string_lossy().to_string()
}

fn png(path: &std::path::Path, seed: u8) {
    let img = lcc_raster::Rgba8::from_fn(64, 40, |x, y| [(x as u8).wrapping_mul(3).wrapping_add(seed), (y * 5) as u8, 90, 255]);
    let bytes = crate::export::encode_image(&img, &ExportOptions::from_json(&json!({"format": "png"}))).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A library with two PNG photos, both selected.
fn two_photos(tag: &str) -> (Session, lcc_testkit::TempDir, Vec<lcc_catalog::PhotoId>) {
    let dir = temp_dir(tag);
    let src = dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    png(&src.join("a.png"), 1);
    png(&src.join("b.png"), 2);
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("lib"), false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    assert_eq!(ids.len(), 2);
    s.execute("library.select", &json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>()})).unwrap();
    (s, dir, ids)
}

#[test]
fn lightroom_metadata_preset_imports_and_applies_to_the_selection_in_one_step() {
    let (mut s, dir, ids) = two_photos("meta-lr");
    let f = write(&dir.join("Studio Rights.lrtemplate"), LR_METADATA);
    // through Import Profiles & Presets… (preset.import), the route the UI and drag & drop take
    let r = s.execute("preset.import", &json!({"paths": [f]})).unwrap();
    let rows = r["metadataPresets"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{r}");
    assert_eq!(rows[0]["name"], "Studio Rights");
    let unmapped: Vec<&str> = rows[0]["unmapped"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(unmapped.contains(&"intellectualGenre") && unmapped.contains(&"com.example.plugin.field"), "{unmapped:?}");
    assert!(!unmapped.contains(&"headline") && !unmapped.contains(&"iptcSubjectCode"), "{unmapped:?}");
    assert!(r["imported"].as_array().unwrap().is_empty(), "not a develop preset: {r}");
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    let fields = &s.metadata_presets[0].fields;
    assert_eq!(fields["creatorEmail"], "ann@example.org");
    assert_eq!(fields["creatorPostalCode"], "7000", "a number in the file becomes text");
    assert_eq!(fields["copyrightStatus"], "copyrighted");
    // apply to both selected photos: one undo step
    s.execute("metadata.applyPreset", &json!({"name": "studio rights"})).unwrap();
    for id in &ids {
        let m = &s.catalog.photo(*id).unwrap().meta;
        assert_eq!((m.creator.as_str(), m.usage_terms.as_str()), ("Ann Lee", "Editorial use only"));
        assert_eq!((m.contact.email.as_str(), m.contact.city.as_str(), m.contact.job_title.as_str()), ("ann@example.org", "Hobart", "Photographer"));
        assert_eq!((m.headline.as_str(), m.description_writer.as_str(), m.category.as_str()), ("Studio day", "Ann Lee", "ACE"));
        assert_eq!(m.supplemental_categories, ["Portraits", "Studio"]);
        assert_eq!(m.subject_code, ["01000000", "13000000"]);
    }
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(ids.iter().all(|id| s.catalog.photo(*id).unwrap().meta.contact.is_empty()), "both undone at once");
    // importing the same file again adds nothing
    let r = s.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"][0]["skipped"], true, "{r}");
    assert_eq!(s.metadata_presets.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn xmp_metadata_template_imports_and_sidecars_do_not() {
    let dir = temp_dir("meta-xmp");
    let mut s = Session::new();
    let m = lcc_meta::Metadata {
        copyright: Some("© Studio".into()),
        artist: Some("Sam".into()),
        contact: lcc_meta::CreatorContact { phone: "+1 555".into(), ..Default::default() },
        keywords: vec!["studio".into()],
        ..Default::default()
    };
    let mut packet = lcc_meta::write_xmp(&m, None);
    packet = packet.replace("   <dc:rights>", "   <photoshop:Instructions>Hi</photoshop:Instructions>\n   <dc:rights>");
    let f = write(&dir.join("Studio.xmp"), &packet);
    let r = s.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"][0]["name"], "Studio", "{r}");
    assert_eq!(r["imported"][0]["unmapped"], json!(["photoshop:Instructions"]), "{r}");
    let fields = &s.metadata_presets[0].fields;
    assert_eq!((fields["copyright"].as_str(), fields["creatorPhone"].as_str()), (Some("© Studio"), Some("+1 555")));
    assert_eq!(fields["keywords"], json!(["studio"]));
    // a photo's sidecar (rating, capture data) or a develop preset is not a metadata template
    let sidecar = lcc_meta::write_xmp(&lcc_meta::Metadata { rating: Some(3), copyright: Some("x".into()), ..Default::default() }, None);
    let f = write(&dir.join("IMG_1.xmp"), &sidecar);
    let r = s.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["failed"][0][1], "not a metadata preset", "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Other categories and subject codes survive a template's import, our own file and the preset an
/// import applies to each new photo, which doesn't go through `photo.setMeta`.
#[test]
fn metadata_preset_lists_reach_the_photo_at_import() {
    let dir = temp_dir("meta-lists");
    let mut s = Session::new();
    let m = lcc_meta::Metadata {
        supplemental_categories: vec!["Rain".into(), "Rivers".into()],
        subject_code: vec!["17000000".into()],
        ..Default::default()
    };
    let f = write(&dir.join("Weather.xmp"), &lcc_meta::write_xmp(&m, None));
    let r = s.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"][0]["unmapped"], json!([]), "{r}");
    let fields = s.metadata_presets[0].fields.clone();

    let (kept, unmapped) = metadata_files::clean_fields(fields.as_object().unwrap());
    assert!(unmapped.is_empty(), "{unmapped:?}");
    assert_eq!(Value::Object(kept), fields, "an `.lcmeta` file keeps them");
    let (_, unmapped) = metadata_files::clean_fields(json!({"subjectCode": "17000000", "supplementalCategories": [1]}).as_object().unwrap());
    assert_eq!(unmapped, ["subjectCode", "supplementalCategories"], "a list of text or nothing");

    let mut meta = lcc_catalog::Meta { subject_code: vec!["old".into()], ..Default::default() };
    crate::cmd::metadata::apply_to(&mut meta, &fields);
    assert_eq!(meta.supplemental_categories, ["Rain", "Rivers"]);
    assert_eq!(meta.subject_code, ["17000000"], "replaced, like text");
    crate::cmd::metadata::apply_to(&mut meta, &json!({"subjectCode": "not a list", "supplementalCategories": [" a ", "a", ""]}));
    assert_eq!((meta.subject_code.as_slice(), meta.supplemental_categories.as_slice()), (&["17000000".to_string()][..], &["a".to_string()][..]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lightroom_export_preset_maps_every_listed_setting() {
    let dir = temp_dir("export-lr");
    let out = dir.join("out");
    let mut s = Session::new();
    let f = write(&dir.join("Client JPEG.lrtemplate"), &lr_export(&out.to_string_lossy()));
    let r = s.execute("export.importPresets", &json!({"paths": [f]})).unwrap();
    let row = &r["imported"][0];
    assert_eq!(row["name"], "Client JPEG", "{r}");
    let p = &s.export_presets[0].params;
    assert_eq!((p["format"].as_str(), p["quality"].as_i64(), p["limitKb"].as_i64()), (Some("jpeg"), Some(80), Some(500)));
    assert_eq!((p["longEdge"].as_i64(), p["ppi"].as_i64(), p["dontEnlarge"].as_bool()), (Some(48), Some(300), Some(true)));
    assert_eq!((p["sharpen"].as_str(), p["sharpenAmount"].as_str()), (Some("screen"), Some("low")));
    assert_eq!((p["metadata"].as_str(), p["removeLocation"].as_bool()), (Some("copyrightContact"), Some(true)));
    assert_eq!((p["naming"].as_str(), p["customText"].as_str()), (Some("{custom}-{seq:2}"), Some("Client")));
    assert_eq!((p["destinationMode"].as_str(), p["subfolder"].as_str()), (Some("specificFolder"), Some("Client")));
    assert_eq!(p["dir"].as_str(), Some(out.to_string_lossy().as_ref()));
    let unmapped: Vec<&str> = row["unmapped"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(unmapped.iter().any(|u| u.contains("watermark")), "{unmapped:?}");
    assert!(unmapped.iter().any(|u| u.contains("unknown_thing")), "{unmapped:?}");
    // the preset expands as app.export params, and they validate
    let params = s.export_params(&json!({"preset": "Client JPEG"})).unwrap();
    ExportOptions::validate("app.export", &params).unwrap();
    // a single-file export says where itself: the preset's folder is dropped
    let one = s.export_params(&json!({"preset": "Client JPEG", "path": "x.jpg"})).unwrap();
    assert!(one.get("dir").is_none(), "{one}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Lightroom Classic `.lrtemplate` export preset files saved on disk store their keys without the
/// `LR_` prefix (e.g. `format`, `jpeg_quality`, `size_doConstrain`, `outputSharpeningOn`,
/// `embeddedMetadataOption`, `renamingTokensOn`, `tokens`, `collisionHandling`, `useWatermark`)
/// alongside `export_bitDepth = 16`. Importing such a preset preserves every supported setting and
/// clearly lists every unsupported setting.
#[test]
fn unprefixed_lightroom_classic_export_presets_retain_supported_settings_and_list_unsupported_ones() {
    use crate::export::{
        Conflict, DestinationMode, ExportFormat, MetadataPolicy, OutputSpace, ResizeMode, SharpenAmount, SharpenFor, TiffCompression,
    };
    let dir = temp_dir("export-lr-unprefixed");
    let out = dir.join("exports");
    std::fs::create_dir_all(&out).unwrap();
    let jpeg_template = format!(
        r#"s = {{
	id = "3A1B0C55-0000-0000-0000-000000000099",
	internalName = "Gallery Web",
	title = "Gallery Web",
	type = "Export",
	value = {{
		collisionHandling = "overwrite",
		embeddedMetadataOption = "allExceptCameraInfo",
		exportFiltersFromPlugins = {{
			"com.example.plugin",
		}},
		exportServiceProvider = "com.adobe.ag.export.file",
		export_bitDepth = 16,
		export_colorSpace = "AdobeRGB",
		export_destinationPathPrefix = "{folder}",
		export_destinationPathSuffix = "Gallery",
		export_destinationType = "specificFolder",
		export_postProcessing = "openInPhotoshop",
		export_useSubfolder = true,
		extensionCase = "uppercase",
		format = "JPEG",
		includeVideoFiles = false,
		initialSequenceNumber = 5,
		jpeg_limitSize = 1200,
		jpeg_quality = 0.85,
		jpeg_useLimitSize = true,
		outputSharpeningLevel = 3,
		outputSharpeningMedia = "glossy",
		outputSharpeningOn = true,
		reimportExportedPhoto = true,
		removeFaceMetadata = false,
		removeLocationMetadata = true,
		renamingTokensOn = true,
		size_doConstrain = true,
		size_doNotEnlarge = true,
		size_maxHeight = 1080,
		size_maxWidth = 1920,
		size_resizeType = "wh",
		size_resolution = 240,
		size_resolutionUnits = "inch",
		size_units = "pixels",
		tokenCustomString = "Gallery",
		tokens = "{{{{custom_token}}}}_{{{{image_filename_number_suffix}}}}-{{{{date_YYYYMMDD}}}}-{{{{naming_sequenceNumber_3Digits}}}}",
		useWatermark = true,
	}},
	version = 0,
}}
"#,
        folder = out.to_string_lossy().replace('\\', "\\\\")
    );
    let tiff_template = r#"s = {
	id = "3A1B0C55-0000-0000-0000-000000000100",
	internalName = "Print Master TIFF",
	title = "Print Master TIFF",
	type = "Export",
	value = {
		collisionHandling = "skip",
		exportServiceProvider = "com.adobe.ag.export.file",
		export_bitDepth = 16,
		export_colorSpace = "ProPhotoRGB",
		export_destinationType = "sourceFolder",
		format = "TIFF",
		minimizeEmbeddedMetadata = true,
		outputSharpeningLevel = "standard",
		outputSharpeningMedia = "matte",
		outputSharpeningOn = true,
		renamingTokensOn = false,
		size_doConstrain = true,
		size_doNotEnlarge = false,
		size_maxHeight = 8,
		size_maxWidth = 10,
		size_resizeType = "dimensions",
		size_resolution = 300,
		size_resolutionUnits = "inch",
		size_units = "inch",
		tiff_compressionMethod = "compressionMethod_LZW",
	},
	version = 0,
}
"#;
    let f1 = write(&dir.join("Gallery Web.lrtemplate"), &jpeg_template);
    let f2 = write(&dir.join("Print Master TIFF.lrtemplate"), tiff_template);
    let mut s = Session::new();
    let r = s.execute("preset.import", &json!({"paths": [f1, f2]})).unwrap();
    let rows = r["exportPresets"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{r}");

    // 1. Gallery Web JPEG preset: dormant export_bitDepth = 16 does not reject JPEG, and all settings carry over
    let params1 = s.export_params(&json!({"preset": "Gallery Web"})).unwrap();
    let opts1 = ExportOptions::from_params(&params1).unwrap();
    assert_eq!(opts1.format, ExportFormat::Jpeg);
    assert_eq!(opts1.quality, 85);
    assert_eq!(opts1.limit_kb, Some(1200));
    assert_eq!(opts1.color_space, OutputSpace::AdobeRgb);
    assert_eq!(opts1.ppi, 240);
    let resize1 = opts1.resize.expect("resizing preserved");
    assert_eq!(resize1.mode, ResizeMode::WidthHeight);
    assert_eq!((resize1.value as u32, resize1.height, resize1.dont_enlarge), (1920, 1080, true));
    assert_eq!((opts1.sharpen, opts1.sharpen_amount), (SharpenFor::Glossy, SharpenAmount::High));
    assert_eq!((opts1.metadata, opts1.remove_location), (MetadataPolicy::AllExceptCamera, true));
    assert_eq!(opts1.naming, "{custom}_{num}-{date:%Y%m%d}-{seq:3}");
    assert_eq!((opts1.custom_text.as_str(), opts1.start_number), ("Gallery", 5));
    assert_eq!(opts1.destination_mode, DestinationMode::SpecificFolder);
    assert_eq!(opts1.subfolder, "Gallery");
    assert_eq!(opts1.conflict, Conflict::Overwrite);
    assert_eq!(params1["dir"].as_str(), Some(out.to_string_lossy().as_ref()));

    // Unsupported settings are clearly listed on the import report and on the stored preset
    let unmapped1: Vec<&str> = rows[0]["unmapped"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    for expected in ["watermark", "plug-in", "after export", "add to this catalog", "person info", "uppercase", "video"] {
        assert!(unmapped1.iter().any(|u| u.contains(expected)), "missing `{expected}` in {unmapped1:?}");
    }

    // 2. Print Master TIFF preset: 16-bit LZW TIFF, inch Dimensions sizing, minimizeEmbeddedMetadata -> Copyright
    let params2 = s.export_params(&json!({"preset": "Print Master TIFF"})).unwrap();
    let opts2 = ExportOptions::from_params(&params2).unwrap();
    assert_eq!(opts2.format, ExportFormat::Tiff);
    assert_eq!(opts2.bit_depth, Some(16));
    assert_eq!(opts2.tiff_compression, TiffCompression::Lzw);
    assert_eq!(opts2.color_space, OutputSpace::ProPhoto);
    assert_eq!(opts2.ppi, 300);
    let resize2 = opts2.resize.expect("inch dimensions sizing preserved");
    assert_eq!(resize2.mode, ResizeMode::Dimensions);
    assert_eq!((resize2.value as u32, resize2.height, resize2.dont_enlarge), (3000, 2400, false));
    assert_eq!((opts2.sharpen, opts2.sharpen_amount), (SharpenFor::Matte, SharpenAmount::Standard));
    assert_eq!(opts2.metadata, MetadataPolicy::Copyright);
    assert_eq!(opts2.destination_mode, DestinationMode::SameAsOriginal);
    assert_eq!(opts2.conflict, Conflict::Skip);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn naming_tokens_map_or_are_reported() {
    let (n, unknown) = export_preset_files::lr_naming("{{image_name}}_{{date_YYYY}}{{date_MM}}{{date_DD}}-{{naming_sequenceNumber_4Digits}}");
    assert_eq!(n, "{name}_{date:%Y}{date:%m}{date:%d}-{seq:4}");
    assert!(unknown.is_empty());
    let (n, unknown) = export_preset_files::lr_naming("{{com.adobe.title}} {{mystery}} {{unclosed");
    assert_eq!(n, "{title}  {{unclosed");
    assert_eq!(unknown, ["mystery"]);
}

#[test]
fn own_preset_files_round_trip_with_rename() {
    let dir = temp_dir("preset-files");
    let mut s = Session::new();
    s.execute("metadata.savePreset", &json!({"name": "Rights", "fields": {"copyright": "© A", "creatorEmail": "a@b.c"}})).unwrap();
    s.execute("metadata.renamePreset", &json!({"name": "rights", "newName": "My Rights"})).unwrap();
    s.execute(
        "export.savePreset",
        &json!({"name": "Web", "params": {"format": "jpeg", "quality": 70, "longEdge": 1600, "dir": "/tmp/web", "ids": [1]}}),
    )
    .unwrap();
    assert!(s.export_presets[0].params.get("ids").is_none(), "a selection is not a setting");
    assert_eq!(s.export_presets[0].params["dir"], "/tmp/web", "the folder is");
    assert!(s.execute("export.renamePreset", &json!({"name": "Web", "newName": "DNG"})).is_err(), "a built-in's name");
    s.execute("export.renamePreset", &json!({"name": "web", "newName": "Web 1600"})).unwrap();
    let meta = s.execute("metadata.exportPresets", &json!({"path": dir.join("mine").to_string_lossy()})).unwrap();
    let exp = s.execute("export.exportPresets", &json!({"path": dir.join("mine").to_string_lossy()})).unwrap();
    assert!(meta["path"].as_str().unwrap().ends_with(".lcmeta") && exp["path"].as_str().unwrap().ends_with(".lcexport"));
    // into a fresh session, through the general import
    let mut t = Session::new();
    let r = t.execute("preset.import", &json!({"paths": [meta["path"], exp["path"]]})).unwrap();
    assert_eq!(r["metadataPresets"][0]["name"], "My Rights", "{r}");
    assert_eq!(r["exportPresets"][0]["name"], "Web 1600", "{r}");
    assert_eq!(t.metadata_presets[0].fields, s.metadata_presets[0].fields);
    assert_eq!(t.export_presets[0].params, s.export_presets[0].params);
    // a different preset of a name in use is kept beside it
    t.execute("metadata.savePreset", &json!({"name": "My Rights", "fields": {"copyright": "© B"}})).unwrap();
    let r = t.execute("metadata.importPresets", &json!({"paths": [meta["path"]]})).unwrap();
    assert_eq!(r["imported"][0]["name"], "My Rights (2)", "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// End to end: a metadata preset applied to the selection, exported as JPEG and TIFF with an
/// export preset; the files carry the creator, copyright, usage terms and contact details.
#[test]
fn exported_files_carry_the_applied_metadata_preset() {
    let (mut s, dir, ids) = two_photos("meta-export");
    let f = write(&dir.join("Studio Rights.lrtemplate"), LR_METADATA);
    s.execute("preset.import", &json!({"paths": [f]})).unwrap();
    s.execute("metadata.applyPreset", &json!({"name": "Studio Rights"})).unwrap();
    for (format, policy) in [("jpeg", "copyrightContact"), ("tiff", "all"), ("png", "all")] {
        s.execute("export.savePreset", &json!({"name": format!("P {format}"), "params": {"format": format, "longEdge": 32, "metadata": policy}}))
            .unwrap();
        let params = s.export_params(&json!({"preset": format!("P {format}")})).unwrap();
        let o = ExportOptions::from_params(&params).unwrap();
        for id in &ids {
            let e = export_photo(&mut s, *id, &o, 1).unwrap();
            let m = lcc_meta::extract(&e.contents().unwrap());
            assert_eq!(m.artist.as_deref(), Some("Ann Lee"), "{format}: {m:?}");
            assert_eq!(m.copyright.as_deref(), Some("© 2026 Ann Lee"), "{format}");
            assert_eq!(m.usage_terms.as_deref(), Some("Editorial use only"), "{format}");
            assert_eq!(m.copyright_marked, Some(true), "{format}");
            assert_eq!(
                (m.contact.email.as_str(), m.contact.phone.as_str(), m.contact.website.as_str()),
                ("ann@example.org", "+61 3 0000 0000", "https://example.org"),
                "{format}"
            );
            assert_eq!(m.contact.job_title, "Photographer", "{format}");
        }
    }
    // "copyright only" leaves the contact details out
    let o = ExportOptions::from_params(&json!({"format": "jpeg", "longEdge": 32, "metadata": "copyright"})).unwrap();
    let m = lcc_meta::extract(&export_photo(&mut s, ids[0], &o, 1).unwrap().into_contents().unwrap());
    assert!(m.contact.is_empty() && m.copyright.is_some(), "{m:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Preset files are hostile input: truncated, binary, deeply nested or wrongly typed files are
/// an error or "not this kind", never a panic.
#[test]
fn hostile_preset_files_do_not_panic() {
    let deep = format!("s = {{ type = \"Metadata\", value = {}{}", "{".repeat(5000), "}".repeat(5000));
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("a.lrtemplate", b"".to_vec()),
        ("a.lrtemplate", b"s = { type = \"Metadata\", value = ".to_vec()),
        ("a.lrtemplate", b"s = { type = \"Metadata\", value = 5 }".to_vec()),
        ("a.lrtemplate", b"s = { type = \"Metadata\", value = { [\"com.adobe.copyrightState\"] = {}, [\"com.adobe.keywords\"] = true } }".to_vec()),
        ("a.lrtemplate", b"s = { type = \"export\", value = { LR_format = 7, LR_jpeg_quality = -1e308, LR_size_doConstrain = true, LR_size_resizeType = \"longEdge\", LR_size_maxWidth = 1e300, LR_size_units = \"cm\", LR_size_resolution = 0, LR_tokens = \"{{\", LR_renamingTokensOn = true, export_useSubfolder = true, export_destinationPathSuffix = \"../..\" } }".to_vec()),
        ("a.lrtemplate", b"s = { type = \"export\" }".to_vec()),
        ("a.lrtemplate", deep.into_bytes()),
        ("a.lrtemplate", vec![0xff, 0xfe, 0x00, 0x80, 0x7b]),
        ("a.xmp", b"<x:xmpmeta><rdf:RDF><rdf:Description".to_vec()),
        ("a.xmp", vec![0u8; 64]),
        ("a.lcmeta", b"{\"format\": \"photo.metadataPresets\", \"presets\": [{\"name\": 5}, {\"name\": \"x\", \"fields\": [1]}, 3]}".to_vec()),
        ("a.lcmeta", b"{\"format\": \"photo.metadataPresets\", \"presets\": {}}".to_vec()),
        ("a.lcexport", b"{\"format\": \"photo.exportPresets\", \"presets\": [{\"name\": \"x\", \"params\": {\"quality\": \"high\", \"format\": []}}]}".to_vec()),
        ("a.json", b"[[[[[[".to_vec()),
        ("a.zip", b"PK\x03\x04garbage".to_vec()),
    ];
    for (name, bytes) in &cases {
        let _ = metadata_files::parse_bytes(name, bytes, 10_000);
        let _ = export_preset_files::parse_bytes(name, bytes);
    }
    // through the commands too, from disk
    let dir = temp_dir("preset-hostile");
    let mut s = Session::new();
    let paths: Vec<String> = cases
        .iter()
        .enumerate()
        .map(|(i, (name, bytes))| {
            let p = dir.join(format!("{i}-{name}"));
            std::fs::write(&p, bytes).unwrap();
            p.to_string_lossy().to_string()
        })
        .collect();
    s.execute("metadata.importPresets", &json!({"paths": paths})).unwrap();
    s.execute("export.importPresets", &json!({"paths": paths})).unwrap();
    let _ = s.execute("preset.import", &json!({"paths": paths}));
    assert!(s.export_presets.iter().all(|p| ExportOptions::validate("app.export", &p.params).is_ok()), "only presets the exporter takes");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An `.lcexport` file holding `n` export presets, numbered from `start`, named by `name`.
fn many_export_presets(n: usize, start: usize, name: &dyn Fn(usize) -> String) -> Vec<u8> {
    let presets: Vec<Value> = (start..start + n).map(|i| json!({"name": name(i), "params": {"quality": 1 + i % 100, "startNumber": i}})).collect();
    json!({"format": "photo.exportPresets", "version": 1, "presets": presets}).to_string().into_bytes()
}

/// Thousands of export presets sharing one name import in linear time: the names and settings in
/// use are indexed once, instead of every preset being scanned for every name tried.
#[test]
fn many_export_presets_of_one_name_import_quickly() {
    let dir = temp_dir("export-preset-one-name");
    let f = dir.join("same.lcexport");
    std::fs::write(&f, many_export_presets(4_000, 0, &|_| "Same".into())).unwrap();
    let mut s = Session::new();
    let started = std::time::Instant::now();
    let r = s.execute("export.importPresets", &json!({"paths": [f.to_string_lossy()]})).unwrap();
    let took = started.elapsed();
    let names: std::collections::HashSet<String> = s.export_presets.iter().map(|p| p.name.to_ascii_lowercase()).collect();
    assert_eq!((s.export_presets.len(), names.len()), (4_000, 4_000), "{}", r["failed"]);
    assert_eq!((s.export_presets[0].name.as_str(), s.export_presets[1].name.as_str()), ("Same", "Same (2)"));
    assert!(took < std::time::Duration::from_secs(5), "4000 presets of one name took {took:?}");
    // the same file again: only a preset of the same name and settings is skipped (the first); the
    // others' settings are under numbered names, so they are added again, numbered on (as before)
    let again = s.execute("export.importPresets", &json!({"paths": [f.to_string_lossy()]})).unwrap();
    assert_eq!(again["imported"][0]["skipped"], true, "{}", again["imported"][0]);
    assert_eq!((s.export_presets.len(), s.export_presets[4_000].name.as_str()), (7_999, "Same (4001)"));
}

/// One import adds at most `MAX_PRESETS` export presets, however many files and zip entries hold
/// them; the files whose presets were left out are named in `failed`.
#[test]
fn an_export_preset_import_adds_at_most_the_cap() {
    let max = export_preset_files::MAX_PRESETS;
    let dir = temp_dir("export-preset-cap");
    let (a, b) = (dir.join("a.lcexport"), dir.join("b.lcexport"));
    std::fs::write(&a, many_export_presets(6_000, 0, &|i| format!("P{i}"))).unwrap();
    std::fs::write(&b, many_export_presets(6_000, 6_000, &|i| format!("P{i}"))).unwrap();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [a.to_string_lossy(), b.to_string_lossy()]})).unwrap();
    assert_eq!(s.export_presets.len(), max, "{}", r["failed"]);
    let failed = r["failed"].to_string();
    assert!(failed.contains("b.lcexport") && failed.contains(&format!("at most {max}")), "{failed}");
    // zip entries count toward it together
    let (x, y) = (many_export_presets(6_000, 20_000, &|i| format!("Z{i}")), many_export_presets(6_000, 30_000, &|i| format!("Z{i}")));
    let zip = crate::preset_import::tests::zip(&[("x.lcexport", &x), ("y.lcexport", &y)], true);
    let z = dir.join("many.zip");
    std::fs::write(&z, zip).unwrap();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [z.to_string_lossy()]})).unwrap();
    assert_eq!(s.export_presets.len(), max, "{}", r["failed"]);
    assert!(r["failed"].to_string().contains("many.zip"), "{}", r["failed"]);
}

/// An `.lcexport` file of the given preset entries.
fn export_preset_file(presets: Vec<Value>) -> Vec<u8> {
    json!({"format": "photo.exportPresets", "version": 1, "presets": presets}).to_string().into_bytes()
}

/// The `failed` rows of a report as `file: reason` lines.
fn failed_lines(r: &Value) -> Vec<String> {
    r["failed"].as_array().unwrap().iter().map(|f| format!("{}: {}", f[0].as_str().unwrap_or("?"), f[1].as_str().unwrap_or("?"))).collect()
}

/// FX-221: a preset the import leaves out is named in `failed` with its reason, in a file and in a
/// zip entry; a file whose presets were all refused is not "nothing imported, nothing failed".
#[test]
fn skipped_export_presets_are_reported_with_their_reasons() {
    let dir = temp_dir("export-preset-skipped");
    let good = json!({"name": "Good", "params": {"format": "jpeg", "quality": 80}});
    let blank = json!({"name": "  ", "params": {"format": "jpeg"}});
    let no_params = json!({"name": "Flat", "params": [1, 2]});
    let refused = json!({"name": "Refused", "params": {"quality": "high"}});
    // all rejected
    let all_bad = dir.join("all-bad.lcexport");
    std::fs::write(&all_bad, export_preset_file(vec![blank.clone(), no_params.clone(), refused.clone()])).unwrap();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [all_bad.to_string_lossy()]})).unwrap();
    assert!(r["imported"].as_array().unwrap().is_empty() && s.export_presets.is_empty(), "{r}");
    let lines = failed_lines(&r);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines[0].contains("no name"), "{lines:?}");
    assert!(lines[1].contains("`Flat`") && lines[1].contains("params"), "{lines:?}");
    assert!(lines[2].contains("`Refused`") && lines[2].contains("refuse") && lines[2].contains("quality"), "{lines:?}");
    assert!(lines.iter().all(|l| l.contains("all-bad.lcexport")), "{lines:?}");
    // the general import reports them too
    let mut s = Session::new();
    let r = s.execute("preset.import", &json!({"paths": [all_bad.to_string_lossy()]})).unwrap();
    assert_eq!((r["failed"].as_array().unwrap().len(), r["exportPresets"].as_array().unwrap().len()), (3, 0), "{r}");
    // one good among them: it imports, the others are named
    let mixed = dir.join("mixed.lcexport");
    std::fs::write(&mixed, export_preset_file(vec![blank.clone(), good.clone(), refused.clone()])).unwrap();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [mixed.to_string_lossy()]})).unwrap();
    assert_eq!((s.export_presets.len(), failed_lines(&r).len()), (1, 2), "{r}");
    // a file that lists no presets at all says so
    let empty = dir.join("empty.lcexport");
    std::fs::write(&empty, export_preset_file(vec![])).unwrap();
    let r = Session::new().execute("export.importPresets", &json!({"paths": [empty.to_string_lossy()]})).unwrap();
    assert!(failed_lines(&r).iter().any(|l| l.contains("no export presets")), "{r}");
    // an empty file is not an export preset file (unchanged)
    let nothing = dir.join("nothing.lcexport");
    std::fs::write(&nothing, b"").unwrap();
    let r = Session::new().execute("export.importPresets", &json!({"paths": [nothing.to_string_lossy()]})).unwrap();
    assert_eq!(failed_lines(&r).len(), 1, "{r}");

    // zip: a good entry, an entry that fails, a zip inside a zip, an entry with every preset refused,
    // and a file that is not a preset (not reported: bundles hold other things)
    let broken = b"s = { type = \"export\" }".to_vec();
    let all_refused = export_preset_file(vec![blank, refused]);
    let nested = crate::preset_import::tests::zip(&[("in.lcexport", &export_preset_file(vec![good.clone()]))], false);
    let entries: &[(&str, &[u8])] = &[
        ("good.lcexport", &export_preset_file(vec![good.clone()])),
        ("broken.lrtemplate", &broken),
        ("inner.zip", &nested),
        ("refused.lcexport", &all_refused),
        ("README.txt", b"hello"),
    ];
    let z = dir.join("bundle.zip");
    std::fs::write(&z, crate::preset_import::tests::zip(entries, true)).unwrap();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [z.to_string_lossy()]})).unwrap();
    assert_eq!(s.export_presets.len(), 1, "{r}");
    let lines = failed_lines(&r).join("\n");
    for want in ["bundle.zip/broken.lrtemplate", "bundle.zip/inner.zip", "bundle.zip/refused.lcexport"] {
        assert!(lines.contains(want), "missing {want}: {lines}");
    }
    assert!(!lines.contains("README"), "{lines}");
    // a zip where nothing imports still reports why, instead of "not an export preset"
    let z2 = dir.join("allfail.zip");
    std::fs::write(&z2, crate::preset_import::tests::zip(&[("refused.lcexport", &all_refused), ("broken.lrtemplate", &broken)], true)).unwrap();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [z2.to_string_lossy()]})).unwrap();
    let lines = failed_lines(&r);
    assert!(s.export_presets.is_empty() && lines.len() == 3, "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains("not an export preset")), "{lines:?}");
    // a zip with no export presets in it stays "not an export preset"
    let z3 = dir.join("other.zip");
    std::fs::write(&z3, crate::preset_import::tests::zip(&[("README.txt", b"hello")], true)).unwrap();
    let r = Session::new().execute("export.importPresets", &json!({"paths": [z3.to_string_lossy()]})).unwrap();
    assert_eq!(failed_lines(&r).len(), 1, "{r}");
    assert!(failed_lines(&r)[0].contains("not an export preset"), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// FX-221: the skipped presets a file lists are listed up to `MAX_SKIPPED_LISTED`; the rest are
/// counted in one line, never dropped.
#[test]
fn skipped_export_presets_are_listed_up_to_a_limit() {
    let max = export_preset_files::MAX_SKIPPED_LISTED;
    let dir = temp_dir("export-preset-skipped-cap");
    for (n, more) in [(max - 1, 0), (max, 0), (max + 1, 1), (max + 5, 5)] {
        let f = dir.join(format!("n{n}.lcexport"));
        std::fs::write(&f, export_preset_file((0..n).map(|i| json!({"name": format!("P{i}"), "params": {"quality": "high"}})).collect())).unwrap();
        let r = Session::new().execute("export.importPresets", &json!({"paths": [f.to_string_lossy()]})).unwrap();
        let lines = failed_lines(&r);
        assert_eq!(lines.len(), n.min(max) + usize::from(more > 0), "{n}: {}", lines.len());
        match more {
            0 => assert!(!lines.iter().any(|l| l.contains("more export presets")), "{n}"),
            m => assert!(lines.last().unwrap().contains(&format!("and {m} more")), "{n}: {:?}", lines.last()),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// FX-221: one file of exactly the cap imports whole; one more is named as left out (before, the
/// extra preset was dropped without a line).
#[test]
fn a_file_at_the_export_preset_cap_reports_only_what_is_past_it() {
    let max = export_preset_files::MAX_PRESETS;
    let dir = temp_dir("export-preset-file-cap");
    for (n, left_out) in [(max - 1, false), (max, false), (max + 1, true)] {
        let f = dir.join(format!("n{n}.lcexport"));
        std::fs::write(&f, many_export_presets(n, 0, &|i| format!("P{i}"))).unwrap();
        let mut s = Session::new();
        let r = s.execute("export.importPresets", &json!({"paths": [f.to_string_lossy()]})).unwrap();
        assert_eq!(s.export_presets.len(), n.min(max), "{n}");
        assert_eq!(failed_lines(&r).iter().any(|l| l.contains(&format!("at most {max}"))), left_out, "{n}: {:?}", failed_lines(&r));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// FX-223: a Lightroom colour space the exporter's own parser takes imports as that space (before,
/// "Adobe RGB (1998) Compatible", "ROMM RGB" and "ITU-R 2020" were reported as unknown and became
/// sRGB); Lightroom's own spellings still map, and a name nobody knows is reported and left out.
#[test]
fn lightroom_colour_space_names_map_through_the_exporters_parser() {
    use crate::cmd::export_preset_files::lr_export_params;
    use crate::export::OutputSpace;
    let space = |name: &str| {
        let lua = crate::preset_import::parse_lua(&format!("s = {{ value = {{ format = \"JPEG\", export_colorSpace = \"{name}\" }} }}"))
            .unwrap()
            .get("value")
            .unwrap()
            .clone();
        let (p, unmapped) = lr_export_params(&lua);
        (
            p.get("colorSpace").and_then(Value::as_str).map(str::to_string),
            unmapped.into_iter().filter(|u| u.starts_with("colour space")).collect::<Vec<_>>(),
        )
    };
    for (name, want) in [
        ("sRGB", "srgb"),
        ("sRGB IEC61966-2.1", "srgb"),
        ("AdobeRGB", "adobeRgb"),
        ("Adobe RGB (1998)", "adobeRgb"),
        ("Adobe RGB (1998) Compatible", "adobeRgb"),
        ("Wide Gamut RGB", "adobeRgb"),
        ("ProPhotoRGB", "proPhoto"),
        ("ROMM RGB", "proPhoto"),
        ("Display P3", "displayP3"),
        ("P3 D65", "displayP3"),
        ("Rec. 2020", "rec2020"),
        ("HDR Rec2020", "rec2020"),
        ("ITU-R 2020", "rec2020"),
        ("BT.2020", "rec2020"),
    ] {
        assert_eq!(space(name), (Some(want.to_string()), vec![]), "{name}");
        // what the exporter accepts as a name, the importer takes the same way
        if let Some(parsed) = OutputSpace::parse(name) {
            let label = match parsed {
                OutputSpace::Srgb => "srgb",
                OutputSpace::DisplayP3 => "displayP3",
                OutputSpace::AdobeRgb => "adobeRgb",
                OutputSpace::ProPhoto => "proPhoto",
                OutputSpace::Rec2020 => "rec2020",
            };
            assert_eq!(label, want, "{name}");
        }
    }
    // not known: reported by its own spelling, and no colour space is set
    let (set, unmapped) = space("Mystery RGB");
    assert_eq!(set, None);
    assert!(unmapped.len() == 1 && unmapped[0].contains("Mystery RGB"), "{unmapped:?}");
    let (set, unmapped) = space("");
    assert_eq!((set, unmapped.len()), (None, 1));
}

/// FX-222: every setting of a Lightroom export preset that has no counterpart is named in the
/// report, the two person-name privacy settings with what they mean; settings that are mapped, or
/// that belong to a format or a switch this preset doesn't use, are not (before, anything the
/// importer didn't look up was dropped without a row).
#[test]
fn lightroom_export_settings_without_a_counterpart_are_named() {
    use crate::cmd::export_preset_files::lr_export_params;
    let lua = |body: &str| crate::preset_import::parse_lua(&format!("s = {{ value = {{ {body} }} }}")).unwrap().get("value").unwrap().clone();
    let rows = |body: &str| -> Vec<String> {
        lr_export_params(&lua(body))
            .1
            .into_iter()
            .filter(|u| u.starts_with("setting `") || u.contains("more settings") || u.contains("unnamed"))
            .collect()
    };
    let has = |rows: &[String], key: &str| rows.iter().any(|r| r.starts_with(&format!("setting `{key}`")));

    // the settings a real preset carries for formats and switches it doesn't use are not about it
    let jpeg = rows(
        r#"format = "JPEG", jpeg_quality = 0.8, tiff_compressionMethod = "compressionMethod_LZW", tiff_preserveTransparency = false,
           dng_lossyCompression = true, dng_preview = "medium", png_foo = 1, jxl_effort = 7, avif_quality = 0.5,
           renamingTokensOn = false, tokens = "{{image_name}}", tokenCustomString = "x", tokensArchivedToString2 = "x", initialSequenceNumber = 3,
           export_useSubfolder = false, export_destinationPathSuffix = "x", jpeg_useLimitSize = false, jpeg_limitSize = 100,
           size_doConstrain = false, size_maxWidth = 5, size_units = "inch", size_resizeType = "wh", size_megapixels = 5, size_percentage = 50,
           outputSharpeningOn = false, outputSharpeningLevel = 2, outputSharpeningMedia = "screen", useWatermark = false, watermarking_id = "abc""#,
    );
    assert!(jpeg.is_empty(), "{jpeg:?}");
    // …but a key of the chosen format that nothing reads is named
    let dng = rows(r#"format = "DNG", dng_compressed = true, dng_preview = "medium", tiff_foo = 1"#);
    assert_eq!(dng.len(), 1, "{dng:?}");
    assert!(has(&dng, "dng_preview"), "{dng:?}");
    let tokens = rows(
        r#"format = "JPEG", renamingTokensOn = true, tokens = "{{image_name}}", tokenCustomString = "x", tokensArchivedToString2 = "x", initialSequenceNumber = 3"#,
    );
    assert!(tokens.is_empty(), "{tokens:?}");

    // the keys the review named; the person-name ones say what to do
    let named = rows(
        r#"format = "JPEG", includeFaceTagsAsKeywords = false, includeFaceTagsInIptc = true, keywordOptions = "all", LR_keywordsExport = true,
           dng_conversionMethod = "preserveRaw", video_format = "H264", videoCodec = "h264", LR_watermarking_id = "x", gone = nil"#,
    );
    for key in [
        "includeFaceTagsAsKeywords",
        "includeFaceTagsInIptc",
        "keywordOptions",
        "LR_keywordsExport",
        "video_format",
        "videoCodec",
        "LR_watermarking_id",
    ] {
        assert!(has(&named, key), "{key} in {named:?}");
    }
    assert_eq!(named.len(), 7, "{named:?}");
    assert!(!has(&named, "dng_conversionMethod") && !has(&named, "gone"), "{named:?}");
    for key in ["includeFaceTagsAsKeywords", "includeFaceTagsInIptc"] {
        let row = named.iter().find(|r| r.contains(key)).unwrap();
        assert!(row.contains("person names") && row.contains("Remove Person Info"), "{row}");
    }
    assert!(named.iter().any(|r| r.contains("includeFaceTagsAsKeywords` = false")), "{named:?}");
    // #1817: off fails closed, as an unreadable privacy value does: Remove Person Info is turned on
    let person_info = |text: &str| crate::cmd::export_preset_files::lr_export_params(&lua(text)).0.get("removePersonInfo").cloned();
    for (text, on) in [
        (r#"format = "JPEG", includeFaceTagsAsKeywords = false"#, true),
        (r#"format = "JPEG", includeFaceTagsInIptc = false"#, true),
        (r#"format = "JPEG", includeFaceTagsAsKeywords = "maybe""#, true),
        (r#"format = "JPEG", includeFaceTagsAsKeywords = true, includeFaceTagsInIptc = true"#, false),
        (r#"format = "JPEG""#, false),
    ] {
        assert_eq!(person_info(text) == Some(json!(true)), on, "{text}");
    }

    // a key spelled two ways is one row; the spelling is the file's; list entries without a name
    let twice = rows(r#"format = "JPEG", mystery = 1, LR_mystery = 2, export_Mystery = 3, "first", "second""#);
    assert_eq!(twice.len(), 2, "{twice:?}");
    assert!(has(&twice, "mystery") && twice.iter().any(|r| r.starts_with("2 unnamed entries")), "{twice:?}");
    // a very long key is cut at a character boundary
    let long = rows(&format!("format = \"JPEG\", [\"{}\"] = 1", "é".repeat(200)));
    assert_eq!(long.len(), 1, "{long:?}");
    assert!(long[0].chars().count() < 120, "{}", long[0]);
    // the keys the fixture presets carry are all accounted for, mapped or inert
    let dir = temp_dir("export-lr-keys");
    let r = Session::new()
        .execute("export.importPresets", &json!({"paths": [write(&dir.join("Client JPEG.lrtemplate"), &lr_export("/tmp/x"))]}))
        .unwrap();
    let unmapped = r["imported"][0]["unmapped"].to_string();
    assert!(!unmapped.contains("setting `"), "{unmapped}");
    // …and a preset with an unmapped key says so in the import report and the stored preset
    let text = lr_export("/tmp/x").replace("LR_useWatermark = true,", "LR_useWatermark = true,\n\t\tLR_includeFaceTagsAsKeywords = false,");
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [write(&dir.join("Faces.lrtemplate"), &text)]})).unwrap();
    assert!(r["imported"][0]["unmapped"].to_string().contains("includeFaceTagsAsKeywords"), "{r}");
    assert!(s.export_presets[0].unmapped.iter().any(|u| u.contains("includeFaceTagsAsKeywords")), "{:?}", s.export_presets[0].unmapped);
    let _ = std::fs::remove_dir_all(&dir);
}

/// FX-222: one preset names at most `MAX_UNREAD_LISTED` settings; the rest are counted in one line.
#[test]
fn unmapped_lightroom_settings_are_listed_up_to_a_limit() {
    use crate::cmd::export_preset_files::{MAX_UNREAD_LISTED, lr_export_params};
    let max = MAX_UNREAD_LISTED;
    for n in [0, 1, max - 1, max, max + 1, max + 7] {
        let keys: String = (0..n).map(|i| format!(", zz_unknown_{i} = {i}")).collect();
        let v = crate::preset_import::parse_lua(&format!("s = {{ value = {{ format = \"JPEG\"{keys} }} }}")).unwrap().get("value").unwrap().clone();
        let (_, unmapped) = lr_export_params(&v);
        let listed = unmapped.iter().filter(|u| u.starts_with("setting `")).count();
        let more: Vec<&String> = unmapped.iter().filter(|u| u.contains("more settings")).collect();
        assert_eq!(listed, n.min(max), "{n}");
        match n.checked_sub(max).filter(|m| *m > 0) {
            None => assert!(more.is_empty(), "{n}: {more:?}"),
            Some(m) => assert!(more.len() == 1 && more[0].starts_with(&format!("and {m} more")), "{n}: {more:?}"),
        }
    }
}

/// `FreeNames::claim` gives each name `free_name` gives, one claim after another (case ignored).
#[test]
fn free_names_give_what_free_name_gives() {
    let in_use = ["Same", "same (2)", "Other (3)", "X"];
    let mut taken: Vec<String> = in_use.iter().map(|s| s.to_string()).collect();
    let mut names = metadata_files::FreeNames::new(in_use);
    for ask in ["Same", "SAME", "Same", "Other", "Other", "Other", "New", "new", "X (2)", "X", "X", "Same (4)", "Same", ""] {
        let want = metadata_files::free_name(ask, |n| taken.iter().any(|t| t.eq_ignore_ascii_case(n)));
        assert_eq!(names.claim(ask), want, "{ask:?}");
        taken.push(want);
    }
}

/// A crafted file of thousands of presets sharing a name and differing only in their fields used to take cubic time in
/// the number of presets (a hang on the UI thread): each is named in turn from an index, the identical ones are skipped,
/// and one import adds at most 10,000 in all, saying so.
#[test]
fn importing_many_presets_of_one_name_is_linear_unique_and_capped_with_a_note() {
    let dir = temp_dir("meta-many");
    let mut s = Session::new();
    let n = 3000usize;
    let list = |name: &str, count: usize| -> String {
        let presets: Vec<Value> = (0..count).map(|i| json!({"name": name, "fields": {"title": format!("t{i}")}})).collect();
        json!({"format": "photo.metadataPresets", "version": 1, "presets": presets}).to_string()
    };
    let f = write(&dir.join("same.lcmeta"), &list("Same", n));
    let t = std::time::Instant::now();
    let r = s.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
    assert!(t.elapsed() < std::time::Duration::from_secs(10), "took {:?}", t.elapsed());
    assert_eq!(r["imported"].as_array().unwrap().len(), n, "{}", r["failed"]);
    let mut names: Vec<String> = s.metadata_presets.iter().map(|m| m.name.to_ascii_lowercase()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), n, "every preset has a name of its own");
    assert!(names.contains(&"same".to_string()) && names.contains(&format!("same ({n})").to_lowercase()));
    // (identity is the file's name and fields: a preset that was renamed on import is not found again by its old name)
    // an identical preset (name ignoring case, and fields) later in an import is skipped
    let mut d = Session::new();
    let twice = json!({"format": "photo.metadataPresets", "presets": [{"name": "D", "fields": {"title": "x"}}, {"name": "d", "fields": {"title": "x"}}, {"name": "D", "fields": {"title": "y"}}]});
    let f = write(&dir.join("twice.lcmeta"), &twice.to_string());
    let r = d.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
    let skipped: Vec<bool> = r["imported"].as_array().unwrap().iter().map(|row| row["skipped"] == true).collect();
    assert_eq!(skipped, [false, true, false], "{r}");
    assert_eq!(d.metadata_presets.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["D", "D (2)"]);

    // across files, one import adds at most 10,000 and says what it left out
    let mut s = Session::new();
    let a = write(&dir.join("a.lcmeta"), &list("A", 6000));
    let b = write(&dir.join("b.lcmeta"), &list("B", 6000));
    let r = s.execute("metadata.importPresets", &json!({"paths": [a, b]})).unwrap();
    assert_eq!(r["imported"].as_array().unwrap().len(), 10_000, "{}", r["failed"]);
    assert_eq!(s.metadata_presets.len(), 10_000);
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0][1].as_str().unwrap().contains("at most 10000"), "{failed:?}");
    assert_eq!(meta_import_summary(&r), (10_000, 2000, vec![CAP_CODE.to_string()], 1), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The most metadata presets one import adds, and the `code` of the warning that says it left some out.
const CAP: usize = 10_000;
const CAP_CODE: &str = metadata_files::CAP_WARNING_CODE;

/// An `.lcmeta` file of `count` presets named `{prefix}{i}`, each with fields of its own (none is a duplicate).
fn meta_list(prefix: &str, count: usize) -> String {
    let presets: Vec<Value> = (0..count).map(|i| json!({"name": format!("{prefix}{i}"), "fields": {"title": format!("t{i}")}})).collect();
    json!({"format": "photo.metadataPresets", "version": 1, "presets": presets}).to_string()
}

/// What a metadata-preset import reports, from `metadata.importPresets` or `preset.import` alike: (rows of metadata
/// presets, presets the cap left out, codes of the warnings, `failed` rows that name the cap). Each warning is checked
/// to carry the cap and the count.
fn meta_import_summary(r: &Value) -> (usize, u64, Vec<String>, usize) {
    let (rows, left) = match r.get("metadataPresets") {
        Some(rows) => (rows, &r["metadataPresetsLeftOut"]),
        None => (&r["imported"], &r["leftOut"]),
    };
    let warnings = r["warnings"].as_array().unwrap();
    for w in warnings {
        assert_eq!((w["limit"].as_u64(), &w["leftOut"]), (Some(CAP as u64), left), "{w}");
    }
    let codes = warnings.iter().map(|w| w["code"].as_str().unwrap().to_string()).collect();
    let cap_rows = r["failed"].as_array().unwrap().iter().filter(|f| f[1].as_str().is_some_and(|t| t.contains("at most 10000"))).count();
    (rows.as_array().unwrap().len(), left.as_u64().unwrap(), codes, cap_rows)
}

/// The cap is one cap over the whole import, whichever command reads the files: a single `.lcmeta` list and a zip of
/// several lists, at one below, at and one above [`CAP`], through `metadata.importPresets` and `preset.import`. Over it,
/// the import adds exactly [`CAP`], counts the rest in `leftOut`, carries a typed warning and a `failed` row; at or
/// below it says nothing of the kind. (A zip entry after the cap is reached is counted too, not read.)
#[test]
fn the_metadata_preset_cap_is_one_count_over_the_import_at_the_boundary() {
    let dir = temp_dir("meta-cap");
    let want = |n: usize| -> (usize, u64, Vec<String>, usize) {
        let left = n.saturating_sub(CAP);
        (n.min(CAP), left as u64, if left > 0 { vec![CAP_CODE.to_string()] } else { vec![] }, usize::from(left > 0))
    };
    for n in [CAP - 1, CAP, CAP + 1] {
        let single = write(&dir.join(format!("single-{n}.lcmeta")), &meta_list("S", n));
        // a zip of three lists, the sizes adding up to `n`
        let (a, b) = (n / 3, n / 3);
        let bundle = crate::preset_import::tests::zip(
            &[
                ("one.lcmeta", meta_list("A", a).as_bytes()),
                ("two.lcmeta", meta_list("B", b).as_bytes()),
                ("three.lcmeta", meta_list("C", n - a - b).as_bytes()),
            ],
            false,
        );
        let zip_path = dir.join(format!("bundle-{n}.zip"));
        std::fs::write(&zip_path, bundle).unwrap();
        let zip_path = zip_path.to_string_lossy().to_string();
        for (what, path) in [("single", &single), ("zip", &zip_path)] {
            for command in ["metadata.importPresets", "preset.import"] {
                let mut s = Session::new();
                let r = s.execute(command, &json!({"paths": [path], "dryRun": true})).unwrap();
                assert_eq!(meta_import_summary(&r), want(n), "{what} of {n} through {command}: {}", r["failed"]);
            }
        }
    }
    // one real (not dry) import above the cap adds exactly the cap
    let mut s = Session::new();
    let big = write(&dir.join("big.lcmeta"), &meta_list("Big", CAP + 1));
    let r = s.execute("metadata.importPresets", &json!({"paths": [big]})).unwrap();
    assert_eq!((s.metadata_presets.len(), r["leftOut"].as_u64()), (CAP, Some(1)), "{}", r["failed"]);

    // past the cap, a later entry of the bundle (a list, or a one-preset Lightroom template) is counted, not read
    let tail = crate::preset_import::tests::zip(
        &[("full.lcmeta", meta_list("F", CAP).as_bytes()), ("more.lcmeta", meta_list("M", 5).as_bytes()), ("t.lrtemplate", LR_METADATA.as_bytes())],
        false,
    );
    let parsed = metadata_files::parse_bytes("tail.zip", &tail, CAP).unwrap().unwrap();
    assert_eq!((parsed.found.len(), parsed.left_out), (CAP, 6));
    // the room a read is given is never exceeded (nothing past it is built): 0, 1, and the whole file
    for room in [0usize, 1, CAP] {
        let parsed = metadata_files::parse_bytes("tail.zip", &tail, room).unwrap().unwrap();
        assert_eq!((parsed.found.len(), parsed.left_out), (room, CAP + 6 - room), "room {room}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A bundle's refused entries are reported by name with their reason, not dropped: an `.lcmeta` of a later format, one
/// with no `presets` list, an empty list, a zip inside the zip. The good entries beside them import; a bundle of
/// only refused entries says why instead of "not a metadata preset". Through both commands.
#[test]
fn a_bundles_refused_entries_are_reported_with_their_reason() {
    let dir = temp_dir("meta-zip-refused");
    let good = r#"{"format": "photo.metadataPresets", "version": 1, "presets": [{"name": "Good", "fields": {"title": "T"}}]}"#;
    let newer = r#"{"format": "photo.metadataPresets", "version": 2, "presets": [{"name": "New", "fields": {}}]}"#;
    let no_list = r#"{"format": "photo.metadataPresets", "version": 1}"#;
    let empty = r#"{"format": "photo.metadataPresets", "version": 1, "presets": []}"#;
    let inner_zip = crate::preset_import::tests::zip(&[("x.lcmeta", good.as_bytes())], false);
    let reasons = |r: &Value| -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = r["failed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (f[0].as_str().unwrap().rsplit('/').next().unwrap().to_string(), f[1].as_str().unwrap().to_string()))
            .collect();
        v.sort();
        v
    };
    let mixed = crate::preset_import::tests::zip(
        &[
            ("good.lcmeta", good.as_bytes()),
            ("newer.lcmeta", newer.as_bytes()),
            ("nolist.lcmeta", no_list.as_bytes()),
            ("empty.lcmeta", empty.as_bytes()),
            ("inner.zip", &inner_zip),
        ],
        false,
    );
    let only_newer = crate::preset_import::tests::zip(&[("newer.lcmeta", newer.as_bytes())], false);
    for command in ["metadata.importPresets", "preset.import"] {
        let mut s = Session::new();
        let p = dir.join("mixed.zip");
        std::fs::write(&p, &mixed).unwrap();
        let r = s.execute(command, &json!({"paths": [p.to_string_lossy()]})).unwrap();
        assert_eq!(s.metadata_presets.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Good"], "{command}: {r}");
        let got = reasons(&r);
        let find = |name: &str| got.iter().find(|(n, _)| n == name).map(|(_, why)| why.as_str()).unwrap_or("");
        assert!(find("newer.lcmeta").contains("newer version"), "{command}: {got:?}");
        assert!(find("nolist.lcmeta").contains("no `presets` list"), "{command}: {got:?}");
        assert!(find("empty.lcmeta").contains("lists no metadata presets"), "{command}: {got:?}");
        assert!(find("inner.zip").contains("zip inside a zip"), "{command}: {got:?}");
        assert!(!got.iter().any(|(_, why)| why.contains("not a metadata preset")), "{command}: {got:?}");

        let mut s = Session::new();
        let p = dir.join("only-newer.zip");
        std::fs::write(&p, &only_newer).unwrap();
        let r = s.execute(command, &json!({"paths": [p.to_string_lossy()]})).unwrap();
        assert!(s.metadata_presets.is_empty());
        let got = reasons(&r);
        assert!(got.iter().any(|(n, why)| n == "newer.lcmeta" && why.contains("newer version")), "{command}: {got:?}");
        assert!(!got.iter().any(|(_, why)| why == "not a metadata preset"), "{command}: {got:?}");
    }
    // a refusal list is bounded: many refused entries give a bounded number of rows and one line that counts the rest
    let many: Vec<(String, &[u8])> = (0..250).map(|i| (format!("n{i}.lcmeta"), newer.as_bytes())).collect();
    let many_refs: Vec<(&str, &[u8])> = many.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    let big = crate::preset_import::tests::zip(&many_refs, false);
    let parsed = metadata_files::parse_bytes("many.zip", &big, CAP).unwrap().unwrap();
    assert_eq!((parsed.refused.len(), parsed.refused_more), (100, 150));
    let mut failed = Vec::new();
    let mut gathered = metadata_files::Gathered::default();
    assert!(gathered.read("many.zip", &big, &mut failed));
    assert_eq!(failed.len(), 101, "100 listed and one line for the rest");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A preset with no name in an `.lcmeta` file is not imported, and the import says how many (it used to skip them silently).
#[test]
fn nameless_presets_in_a_native_file_are_reported() {
    let dir = temp_dir("meta-nameless");
    let mut s = Session::new();
    let body = r#"{"format": "photo.metadataPresets", "presets": [{"name": "Ok", "fields": {}}, {"fields": {}}, {"name": "  "}, 7]}"#;
    let f = write(&dir.join("n.lcmeta"), body);
    let r = s.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
    assert_eq!(s.metadata_presets.len(), 1, "{r}");
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0][1].as_str().unwrap().starts_with("3 presets without a name"), "{failed:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Lightroom `.lrtemplate`'s country code is carried (the XMP route has its own test above), not listed as unmapped.
#[test]
fn a_lightroom_templates_country_code_is_carried() {
    let dir = temp_dir("meta-lr-cc");
    let mut s = Session::new();
    let body =
        "s = { title = \"Where\", type = \"Metadata\", value = { [\"com.adobe.country\"] = \"Australia\", [\"com.adobe.countryCode\"] = \"AU\" } }";
    let f = write(&dir.join("Where.lrtemplate"), body);
    let r = s.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"][0]["unmapped"], json!([]), "{r}");
    assert_eq!(s.metadata_presets[0].fields["countryCode"], "AU");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An `.lcmeta` file of a later format is refused (its fields may mean other things); the version this app writes, an
/// older or missing one is read. The boundary is 1 (written and read), 2 refused.
#[test]
fn an_lcmeta_file_of_a_newer_version_is_refused() {
    let dir = temp_dir("meta-version");
    let body = |version: &str| format!(r#"{{"format": "photo.metadataPresets"{version}, "presets": [{{"name": "P", "fields": {{"title": "T"}}}}]}}"#);
    for (version, ok) in [
        ("", true),
        (r#", "version": 0"#, true),
        (r#", "version": 1"#, true),
        (r#", "version": 2"#, false),
        (r#", "version": 99999999999"#, false),
        (r#", "version": "1""#, false),
        (r#", "version": -1"#, false),
        (r#", "version": null"#, true),
    ] {
        let mut s = Session::new();
        let f = write(&dir.join("v.lcmeta"), &body(version));
        let r = s.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
        assert_eq!((s.metadata_presets.len(), r["failed"].as_array().unwrap().len()), if ok { (1, 0) } else { (0, 1) }, "{version}: {r}");
    }
    // what this app exports is read back
    let mut s = Session::new();
    let f = write(&dir.join("seed.lcmeta"), &body(""));
    s.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
    let out = dir.join("out.lcmeta").to_string_lossy().into_owned();
    s.execute("metadata.exportPresets", &json!({"path": out})).unwrap();
    let mut t = Session::new();
    let r = t.execute("metadata.importPresets", &json!({"paths": [out]})).unwrap();
    assert_eq!((t.metadata_presets.len(), r["failed"].as_array().unwrap().len()), (1, 0), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A template's country code is carried over, so the import doesn't list it among the fields not carried over.
#[test]
fn a_templates_country_code_is_carried_not_reported_as_unmapped() {
    let dir = temp_dir("meta-cc");
    let mut s = Session::new();
    let m = lcc_meta::Metadata { country: Some("Australia".into()), country_code: Some("AU".into()), ..Default::default() };
    let f = write(&dir.join("Where.xmp"), &lcc_meta::write_xmp(&m, None));
    let r = s.execute("metadata.importPresets", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"][0]["unmapped"], json!([]), "{r}");
    assert_eq!(s.metadata_presets[0].fields["countryCode"], "AU");
    let _ = std::fs::remove_dir_all(&dir);
}

/// FX-184: the privacy options fail closed. A Lightroom preset's metadata option this table doesn't know (or can't
/// read), or a "remove location" / "remove person info" that is neither on nor off, embeds nothing and removes, and
/// the import report says what applies; before, the unknown option left everything embedded and an unreadable switch
/// was dropped without a word. The lenient reader of stored presets and prefs does the same; absent keeps the default.
#[test]
fn unreadable_privacy_options_fail_closed() {
    use crate::cmd::export_preset_files::lr_export_params;
    use crate::export::{ExportOptions, MetadataPolicy};
    let lua = |body: &str| {
        crate::preset_import::parse_lua(&format!("s = {{ value = {{ format = \"JPEG\", {body} }} }}")).unwrap().get("value").unwrap().clone()
    };
    for body in [r#"embeddedMetadataOption = "everythingNew""#, "embeddedMetadataOption = 3"] {
        let (p, unmapped) = lr_export_params(&lua(body));
        assert_eq!(p.get("metadata"), Some(&json!("none")), "{body}");
        assert!(unmapped.iter().any(|u| u.starts_with("metadata") && u.contains("no metadata is embedded")), "{body}: {unmapped:?}");
    }
    let (p, unmapped) = lr_export_params(&lua(r#"embeddedMetadataOption = "copyrightOnly""#));
    assert_eq!((p.get("metadata"), unmapped.iter().any(|u| u.starts_with("metadata"))), (Some(&json!("copyright")), false), "a known one maps");
    let (p, _) = lr_export_params(&lua(""));
    assert_eq!(p.get("metadata"), None, "absent: the default");
    for (key, param) in [("removeLocationMetadata", "removeLocation"), ("removeFaceMetadata", "removePersonInfo")] {
        let (p, unmapped) = lr_export_params(&lua(&format!(r#"{key} = "maybe""#)));
        assert_eq!(p.get(param), Some(&json!(true)), "{key}");
        assert!(unmapped.iter().any(|u| u.contains("not readable as on or off")), "{key}: {unmapped:?}");
        let (p, _) = lr_export_params(&lua(&format!("{key} = true")));
        assert_eq!(p.get(param), Some(&json!(true)), "{key}");
        let (p, unmapped) = lr_export_params(&lua(""));
        assert_eq!(p.get(param), None, "{key} absent");
        assert!(!unmapped.iter().any(|u| u.contains("not readable")), "{unmapped:?}");
    }
    let (p, _) = lr_export_params(&lua("removeLocationMetadata = false"));
    assert_eq!(p.get("removeLocation"), Some(&json!(false)));

    // the lenient reader (stored presets, last export, dialog prefill)
    let read = |v: serde_json::Value| ExportOptions::from_json(&v);
    for bad in [json!("everythingNew"), json!(7), json!({"x": 1})] {
        assert_eq!(read(json!({"metadata": bad})).metadata, MetadataPolicy::None, "{bad}");
    }
    assert_eq!(read(json!({"metadata": "copyright"})).metadata, MetadataPolicy::Copyright);
    assert_eq!(read(json!({})).metadata, MetadataPolicy::All, "absent: the default");
    assert_eq!(read(json!({"metadata": null})).metadata, MetadataPolicy::All, "null: the default");
    for bad in [json!("yes"), json!(0), json!([])] {
        let o = read(json!({"removeLocation": bad, "removePersonInfo": bad}));
        assert!(o.remove_location && o.remove_person_info, "{bad}");
    }
    let o = read(json!({"removeLocation": false, "removePersonInfo": null}));
    assert!(!o.remove_location && !o.remove_person_info);
}

/// A Lightroom export preset's start number is carried over from 0 to the top of the accepted range (FX-238); one past
/// it is dropped and the Export dialog's default stays.
#[test]
fn a_lightroom_start_number_is_taken_across_the_accepted_range() {
    let dir = temp_dir("export-lr-start-number");
    let template = |n: usize, name: &str, start: u32| {
        let text = format!(
            "s = {{\n\tid = \"3A1B0C55-0000-0000-0000-00000000020{n}\",\n\tinternalName = \"{name}\",\n\ttitle = \"{name}\",\n\ttype = \"Export\",\n\tvalue = {{\n\t\texportServiceProvider = \"com.adobe.ag.export.file\",\n\t\tformat = \"JPEG\",\n\t\tinitialSequenceNumber = {start},\n\t\trenamingTokensOn = true,\n\t\ttokens = \"{{{{naming_sequenceNumber_3Digits}}}}\",\n\t}},\n\tversion = 0,\n}}\n"
        );
        write(&dir.join(format!("{name}.lrtemplate")), &text)
    };
    let top = crate::export::START_NUMBER_RANGE.1;
    let paths = [template(0, "Zero", 0), template(1, "Top", top), template(2, "Past", top + 1)];
    let mut s = Session::new();
    s.execute("preset.import", &json!({"paths": paths})).unwrap();
    let start = |name: &str| ExportOptions::from_params(&s.export_params(&json!({"preset": name})).unwrap()).unwrap().start_number;
    assert_eq!(start("Zero"), 0, "0 is accepted");
    assert_eq!(start("Top"), top);
    assert_eq!(start("Past"), 1, "past the range: the default start");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Parse the `value` table of a Lightroom export preset written as `body` (a list of `key = value` entries).
fn lr_value(body: &str) -> crate::preset_import::Lua {
    crate::preset_import::parse_lua(&format!("s = {{ value = {{ {body} }} }}")).unwrap().get("value").unwrap().clone()
}

/// The four values Lightroom writes for "If file exists", under its own key `collisionHandling`: "Rename" is our Add
/// number, so it says nothing; "Ask what to do" has no counterpart (an export never stops to ask), so the report names
/// it and what the preset does instead; Overwrite and Skip map and say nothing.
#[test]
fn lightroom_existing_files_setting_ask_is_reported_and_the_others_are_not() {
    use crate::cmd::export_preset_files::lr_export_params;
    let read = |v: &str| lr_export_params(&lr_value(&format!(r#"format = "JPEG", collisionHandling = "{v}""#)));
    let (p, unmapped) = read("ask");
    assert!(p.get("conflict").is_none(), "{p:?}");
    assert_eq!(unmapped.len(), 1, "{unmapped:?}");
    assert!(unmapped[0].contains("Ask what to do") && unmapped[0].contains("adds a number"), "{unmapped:?}");
    let (p, unmapped) = read("rename");
    assert!(p.get("conflict").is_none() && unmapped.is_empty(), "{p:?} {unmapped:?}");
    let (p, unmapped) = read("overwrite");
    assert_eq!((p.get("conflict").and_then(Value::as_str), unmapped.is_empty()), (Some("overwrite"), true), "{unmapped:?}");
    let (p, unmapped) = read("skip");
    assert_eq!((p.get("conflict").and_then(Value::as_str), unmapped.is_empty()), (Some("skip"), true), "{unmapped:?}");
    // a value Lightroom does not write is still named, as before
    let (_, unmapped) = read("mystery");
    assert!(unmapped.iter().any(|u| u.contains("mystery")), "{unmapped:?}");
    // the report reaches the import result and the stored preset
    let dir = temp_dir("export-lr-ask");
    let text = lr_export("/tmp/x").replace("export_collisionHandling = \"rename\"", "export_collisionHandling = \"ask\"");
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [write(&dir.join("Ask.lrtemplate"), &text)]})).unwrap();
    assert!(r["imported"][0]["unmapped"].to_string().contains("Ask what to do"), "{r}");
    assert!(s.export_presets[0].unmapped.iter().any(|u| u.contains("Ask what to do")), "{:?}", s.export_presets[0].unmapped);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Lightroom writes `naming_sequenceNumber_*` (Sequence #), `naming_operationSequence_*` (Image #) and
/// `naming_sequenceTotal_*` (Total #). Only the first has a counterpart (`{seq:N}`); the other two are reported as unknown
/// file name tokens. The spellings `naming_imageNumber_*` and `naming_totalNumber_*` are not ones Lightroom writes
/// (it renders the second as nothing), so they are no longer read as the sequence number: they are reported like any
/// unknown token (before, a total came out as `{seq}`).
#[test]
fn lightroom_numbering_tokens_map_only_the_sequence_number() {
    let name = |t: &str| export_preset_files::lr_naming(t);
    for (digits, ours) in [("1Digit", "{seq:1}"), ("3Digits", "{seq:3}"), ("9Digits", "{seq:9}")] {
        let (n, unknown) = name(&format!("{{{{naming_sequenceNumber_{digits}}}}}"));
        assert_eq!((n.as_str(), unknown.is_empty()), (ours, true), "{digits}");
    }
    // Image # and Total # as Lightroom writes them: reported, left out of the name
    let (n, unknown) = name("{{image_name}}-{{naming_operationSequence_3Digits}}-of-{{naming_sequenceTotal_2Digits}}");
    assert_eq!(n, "{name}--of-");
    assert_eq!(unknown, ["naming_operationSequence_3Digits", "naming_sequenceTotal_2Digits"]);
    // spellings Lightroom does not write: reported, never `{seq}`
    let (n, unknown) = name("{{naming_imageNumber_4Digits}}|{{naming_totalNumber_2Digits}}|{{naming_imageNumber}}");
    assert_eq!(n, "||", "{n}");
    assert_eq!(unknown, ["naming_imageNumber_4Digits", "naming_totalNumber_2Digits", "naming_imageNumber"]);
    // and through a whole preset the report names them
    let (_, unmapped) = crate::cmd::export_preset_files::lr_export_params(&lr_value(
        r#"format = "JPEG", renamingTokensOn = true, tokens = "{{naming_totalNumber_2Digits}}{{naming_sequenceTotal_2Digits}}""#,
    ));
    assert_eq!(unmapped, ["file name token `naming_totalNumber_2Digits`", "file name token `naming_sequenceTotal_2Digits`"]);
}

/// A preset read from a file has one list of settings it could not carry over: the row in the import report, the
/// stored preset and (for a Lightroom file) the importer's own list are the same, for a Lightroom file and for ours.
#[test]
fn a_presets_unmapped_list_is_the_same_in_the_report_and_the_stored_preset() {
    let dir = temp_dir("export-preset-unmapped-once");
    let lr = write(
        &dir.join("Faces.lrtemplate"),
        &lr_export("/tmp/x").replace("LR_useWatermark = true,", "LR_useWatermark = true,\n\t\tLR_includeFaceTagsAsKeywords = false,"),
    );
    let native = dir.join("Own.lcexport");
    std::fs::write(&native, export_preset_file(vec![json!({"name": "Own", "params": {"format": "jpeg", "quality": 80, "futureKey": 1}})])).unwrap();
    for path in [lr, native.to_string_lossy().to_string()] {
        let mut s = Session::new();
        let r = s.execute("export.importPresets", &json!({"paths": [path]})).unwrap();
        let row: Vec<&str> = r["imported"][0]["unmapped"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(!row.is_empty(), "{r}");
        assert_eq!(row, s.export_presets[0].unmapped.iter().map(String::as_str).collect::<Vec<_>>(), "{path}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The settings of an `.lcexport` file that name one export run rather than a preset (`id`, `ids`, `path`, `preset`,
/// `background`, `pluginDestination`: which photos, where, which preset, in the background, to which plug-in) are left
/// out of the imported preset and not listed in the report: our own exporter never writes them into a preset, so
/// listing them would be noise next to the settings that were really not carried over (`futureKey`). `dir`, the
/// destination folder, is a setting and is kept.
#[test]
fn export_run_parameters_in_an_own_preset_file_are_dropped_without_a_report_line() {
    let dir = temp_dir("export-preset-run-params");
    let params = json!({
        "format": "jpeg", "quality": 80, "dir": "/tmp/out", "futureKey": 1,
        "id": 3, "ids": [1, 2], "path": "/tmp/a.jpg", "preset": "Other", "background": true, "pluginDestination": "x",
    });
    let file = dir.join("Run.lcexport");
    std::fs::write(&file, export_preset_file(vec![json!({"name": "Run", "params": params})])).unwrap();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let p = &s.export_presets[0].params;
    for k in ["id", "ids", "path", "preset", "background", "pluginDestination"] {
        assert!(p.get(k).is_none(), "{k} in {p}");
    }
    assert_eq!((p["quality"].as_i64(), p["dir"].as_str()), (Some(80), Some("/tmp/out")), "{p}");
    assert_eq!(r["imported"][0]["unmapped"], json!(["futureKey"]), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Lightroom preset with no `size_doConstrain` key imports at full size (`longEdge: 0`): Lightroom always writes the
/// key, so such a file did not come from it, and the other size keys are not read. With the key `false` the other
/// size keys are ignored too, and are not reported as settings without a counterpart. With it `true` they are read.
#[test]
fn a_lightroom_preset_without_constrain_imports_at_full_size() {
    use crate::cmd::export_preset_files::lr_export_params;
    let sizes = r#"size_maxWidth = 800, size_maxHeight = 600, size_resizeType = "wh", size_units = "pixels", size_doNotEnlarge = true, size_megapixels = 3, size_percentage = 50"#;
    for constrain in ["", "size_doConstrain = false,"] {
        let (p, unmapped) = lr_export_params(&lr_value(&format!(r#"format = "JPEG", {constrain} {sizes}"#)));
        assert_eq!(p.get("longEdge"), Some(&json!(0)), "[{constrain}] {p:?}");
        for k in ["width", "height", "fit", "dontEnlarge", "megapixels", "percent", "shortEdge"] {
            assert!(p.get(k).is_none(), "[{constrain}] {k} in {p:?}");
        }
        assert!(!unmapped.iter().any(|u| u.contains("size_")), "[{constrain}] {unmapped:?}");
    }
    let (p, _) = lr_export_params(&lr_value(&format!(r#"format = "JPEG", size_doConstrain = true, {sizes}"#)));
    assert_eq!((p.get("width"), p.get("height"), p.get("longEdge")), (Some(&json!(800)), Some(&json!(600)), None), "{p:?}");
}

/// Lightroom's JPEG quality is a fraction of 1: 1 is 100 and 0.01 is 1 (both round-trip through Lightroom itself);
/// a value above 1 is read as already a percentage.
#[test]
fn a_lightroom_jpeg_quality_is_a_fraction_of_one() {
    use crate::cmd::export_preset_files::lr_export_params;
    let quality = |q: &str| lr_export_params(&lr_value(&format!(r#"format = "JPEG", jpeg_quality = {q}"#))).0.get("quality").and_then(Value::as_i64);
    assert_eq!(quality("1"), Some(100));
    assert_eq!(quality("0.01"), Some(1));
    assert_eq!(quality("0.8"), Some(80));
    assert_eq!(quality("2"), Some(2), "above 1: a percentage already");
    assert_eq!(quality("85"), Some(85));
}

/// An `.lcexport` file with two export presets, `A` and `B`.
fn two_export_presets(path: &std::path::Path) -> String {
    let presets = json!([{"name": "A", "params": {"quality": 70}}, {"name": "B", "params": {"quality": 80}}]);
    write(path, &json!({"format": "photo.exportPresets", "version": 1, "presets": presets}).to_string())
}

/// What a wrong-typed `dryRun` of `export.importPresets` does: a refusal that names `dryRun`, and the library
/// untouched: a string `"true"` meant a dry run, and ran the import for real.
#[test]
fn a_wrong_typed_dry_run_is_refused_and_imports_nothing() {
    let dir = temp_dir("export-preset-dry-run-type");
    let f = two_export_presets(&dir.join("two.lcexport"));
    for bad in [json!("true"), json!("false"), json!(1), json!(0), json!({}), json!([true]), json!(1.5), json!("")] {
        let mut s = Session::new();
        let e = s.execute("export.importPresets", &json!({"paths": [f], "dryRun": bad})).unwrap_err().to_string();
        assert!(e.contains("`dryRun` must be true or false"), "{bad}: {e}");
        assert!(s.export_presets.is_empty(), "{bad}: imported for real");
    }
    // true: a dry run, reported but not added; false, absent and null: the import is real
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [f], "dryRun": true})).unwrap();
    assert_eq!((r["imported"].as_array().map(Vec::len), s.export_presets.len()), (Some(2), 0), "{r}");
    for given in [json!({"dryRun": false}), json!({"dryRun": null}), json!({})] {
        let mut s = Session::new();
        let mut p = json!({"paths": [f]});
        p.as_object_mut().unwrap().extend(given.as_object().unwrap().clone());
        s.execute("export.importPresets", &p).unwrap();
        assert_eq!(s.export_presets.len(), 2, "{given}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `paths` entries that are not text are refused, not dropped: the other paths are not imported either.
#[test]
fn an_export_preset_import_refuses_a_path_that_is_not_text() {
    let dir = temp_dir("export-preset-path-type");
    let f = two_export_presets(&dir.join("two.lcexport"));
    for paths in [json!([f, 5]), json!([f, null]), json!([f, ["x"]]), json!(f), json!({"a": f})] {
        let mut s = Session::new();
        let e = s.execute("export.importPresets", &json!({"paths": paths})).unwrap_err().to_string();
        assert!(e.contains("`paths` must be an array of file or folder paths"), "{paths}: {e}");
        assert!(s.export_presets.is_empty(), "{paths}");
    }
    // null or absent is the old "missing" refusal
    let e = Session::new().execute("export.importPresets", &json!({"paths": null})).unwrap_err().to_string();
    assert!(e.contains("missing `paths`"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a wrong-typed `names` of `export.exportPresets` does: a refusal that names `names`, and no file written
/// (a string, a number or an object used to mean "every preset"; a non-text entry was dropped).
#[test]
fn a_wrong_typed_names_is_refused_and_writes_no_file() {
    let dir = temp_dir("export-preset-names-type");
    let mut s = Session::new();
    s.execute("export.importPresets", &json!({"paths": [two_export_presets(&dir.join("two.lcexport"))]})).unwrap();
    assert_eq!(s.export_presets.len(), 2);
    let out = dir.join("out.lcexport");
    for names in [
        json!("A"),
        json!(5),
        json!(true),
        json!({"A": 1}),
        json!(["A", 5]),
        json!([5]),
        json!([null, "A"]),
        json!(["A", ["B"]]),
        json!([{"name": "A"}]),
    ] {
        let e = s.execute("export.exportPresets", &json!({"path": out.to_string_lossy(), "names": names})).unwrap_err().to_string();
        assert!(e.contains("`names` must be an array of preset names"), "{names}: {e}");
        assert!(!out.exists(), "{names}: a file was written");
    }
    // the entry that is wrong is named by position
    let e = s.execute("export.exportPresets", &json!({"path": out.to_string_lossy(), "names": ["A", 5]})).unwrap_err().to_string();
    assert!(e.contains("entry 2 is 5"), "{e}");
    // absent and null: every preset; an array of text: those, matched without case
    for (given, count) in [(json!({}), 2), (json!({"names": null}), 2), (json!({"names": ["a"]}), 1), (json!({"names": ["A", "b"]}), 2)] {
        let mut p = json!({"path": out.to_string_lossy()});
        p.as_object_mut().unwrap().extend(given.as_object().unwrap().clone());
        let r = s.execute("export.exportPresets", &p).unwrap();
        assert_eq!(r["count"], count, "{given}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn expand(folder: &std::path::Path, limits: crate::walk::Limits) -> crate::presets::Expanded {
    crate::presets::expand_preset_paths_reporting(&[folder.to_string_lossy().to_string()], &mut std::collections::HashSet::new(), limits)
}

/// The walk limits are reported at the boundary: a folder of `n` entries read with a limit of `n - 1` is cut, with `n`
/// and `n + 1` it is not; the same for the depth.
#[test]
fn an_expansion_reports_a_walk_cut_at_the_entry_and_depth_limits() {
    use crate::walk::Limits;
    let dir = temp_dir("export-preset-walk-limits");
    let entries = dir.join("entries");
    std::fs::create_dir_all(&entries).unwrap();
    let n = 5;
    for i in 0..n {
        std::fs::write(entries.join(format!("p{i}.lcexport")), "{}").unwrap();
    }
    for (max_entries, truncated, files) in [(n - 1, true, n - 1), (n, false, n), (n + 1, false, n)] {
        let e = expand(&entries, Limits { max_entries, ..Limits::default() });
        assert_eq!((e.folders.first().map(|f| f.truncated).unwrap_or(false), e.files.len()), (truncated, files), "max_entries {max_entries}");
    }
    // a file at depth 3 (root, a, b): listed when the depth limit is 3 or more, cut at 2
    let deep = dir.join("deep");
    std::fs::create_dir_all(deep.join("a").join("b")).unwrap();
    std::fs::write(deep.join("a").join("b").join("x.lcexport"), "{}").unwrap();
    for (max_depth, truncated, files) in [(2, true, 0), (3, false, 1), (4, false, 1)] {
        let e = expand(&deep, Limits { max_depth, ..Limits::default() });
        assert_eq!((e.folders.first().map(|f| f.truncated).unwrap_or(false), e.files.len()), (truncated, files), "max_depth {max_depth}");
    }
    // nothing to report: no entry
    let e = expand(&deep, Limits::default());
    assert!(e.folders.is_empty(), "{:?}", e.folders);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An import from a folder says what its walk left out: folders it could not list and a walk cut at the depth limit,
/// each as a failed row naming the folder. Files that are not presets (a photo, a text file) are not a failure: no row.
#[test]
fn an_export_preset_import_reports_what_the_folder_walk_left_out() {
    let dir = temp_dir("export-preset-walk-report");
    let folder = dir.join("presets");
    std::fs::create_dir_all(&folder).unwrap();
    two_export_presets(&folder.join("two.lcexport"));
    std::fs::write(folder.join("photo.jpg"), "x").unwrap();
    std::fs::write(folder.join("notes.txt"), "x").unwrap();
    let name = folder.to_string_lossy().to_string();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [name]})).unwrap();
    assert_eq!(s.export_presets.len(), 2, "{r}");
    assert_eq!(r["failed"], json!([]), "files that are not presets in a folder are not reported as failed: {r}");
    // a walk cut at the depth limit (32 levels): the preset below it is not read, and the report says so
    let mut deep = dir.join("deep");
    for _ in 0..crate::walk::MAX_DEPTH + 1 {
        deep = deep.join("d");
    }
    std::fs::create_dir_all(&deep).unwrap();
    two_export_presets(&deep.join("below.lcexport"));
    let root = dir.join("deep").to_string_lossy().to_string();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [root]})).unwrap();
    assert!(s.export_presets.is_empty(), "{r}");
    let rows = r["failed"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{r}");
    assert_eq!(rows[0][0], json!(root));
    let why = rows[0][1].as_str().unwrap();
    assert!(why.contains("stopped at its limit") && why.contains("32 levels") && why.contains("not read"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Files a folder walk finds only because they have a preset's extension (a `.lrtemplate` that is not Lua, a sidecar
/// `.xmp`, a zip of other things) are skipped without a row, as the manual says; the same files named in the import
/// say why they are no export preset. A damaged `.lcexport` is ours either way and is reported.
#[test]
fn a_folder_import_skips_what_is_no_preset_but_a_named_file_says_why() {
    let dir = temp_dir("export-preset-walk-not-presets");
    let folder = dir.join("project");
    std::fs::create_dir_all(folder.join("deeper")).unwrap();
    two_export_presets(&folder.join("two.lcexport"));
    // (a Lightroom template cut in half: Lua that does not parse)
    let lua = lr_export("/tmp/x");
    let not_lua = lua.get(..lua.len() / 2).unwrap_or_default();
    std::fs::write(folder.join("notes.lrtemplate"), not_lua).unwrap();
    std::fs::write(folder.join("deeper").join("also.lrtemplate"), not_lua).unwrap();
    std::fs::write(folder.join("IMG_1.xmp"), "<x:xmpmeta/>").unwrap();
    // a zip that holds other things, one of them a `.json` with comments and one a `.lrtemplate` that is not Lua
    let others: &[(&str, &[u8])] =
        &[("package.json", b"{ // a comment\n \"name\": 1 }"), ("old.lrtemplate", not_lua.as_bytes()), ("README.txt", b"hi")];
    std::fs::write(folder.join("things.zip"), crate::preset_import::tests::zip(others, true)).unwrap();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [folder.to_string_lossy()]})).unwrap();
    assert_eq!(s.export_presets.len(), 2, "{r}");
    assert_eq!(r["failed"], json!([]), "files a walk found that are no export preset are not failed rows: {r}");
    // a damaged `.lcexport` is an export preset file, found by a walk or not
    std::fs::write(folder.join("broken.lcexport"), "{ not json").unwrap();
    let r = Session::new().execute("export.importPresets", &json!({"paths": [folder.to_string_lossy()]})).unwrap();
    let lines = failed_lines(&r);
    assert!(lines.len() == 1 && lines[0].contains("broken.lcexport") && lines[0].contains("not readable"), "{lines:?}");
    std::fs::remove_file(folder.join("broken.lcexport")).unwrap();
    // the same files named: each says why
    for (file, why) in [("notes.lrtemplate", "not readable"), ("IMG_1.xmp", "not an export preset"), ("things.zip", "")] {
        let path = folder.join(file).to_string_lossy().to_string();
        let r = Session::new().execute("export.importPresets", &json!({"paths": [path]})).unwrap();
        let lines = failed_lines(&r);
        assert!(!lines.is_empty() && lines.iter().all(|l| l.contains(why)), "{file} named: {lines:?}");
    }
    let json_file = dir.join("package.json");
    std::fs::write(&json_file, "{ // a comment\n \"name\": 1 }").unwrap();
    let r = Session::new().execute("export.importPresets", &json!({"paths": [json_file.to_string_lossy()]})).unwrap();
    let lines = failed_lines(&r);
    assert!(lines.len() == 1 && lines[0].contains("package.json") && lines[0].contains("not readable"), "{lines:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A folder inside the import's folder that can't be listed is counted in the report, not silently left out.
#[cfg(unix)]
#[test]
fn an_export_preset_import_reports_a_folder_it_could_not_list() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("export-preset-walk-unreadable");
    let folder = dir.join("presets");
    let locked = folder.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    two_export_presets(&folder.join("two.lcexport"));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&locked).is_ok() {
        let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));
        lcc_testkit::skip!(System, "permissions are not enforced here (running as root?)");
        return;
    }
    let name = folder.to_string_lossy().to_string();
    let r = Session::new().execute("export.importPresets", &json!({"paths": [name]}));
    let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));
    let r = r.unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(2), "{r}");
    let failed = r["failed"].to_string();
    assert!(failed.contains("1 folder inside could not be listed") && failed.contains("presets"), "{failed}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_zip_that_cannot_be_read_is_reported_with_its_reason_by_every_preset_importer() {
    let dir = temp_dir("bad-zip");
    let bad = dir.join("bad.zip");
    std::fs::write(&bad, b"PK\x03\x04 this is not a zip").unwrap();
    let named = bad.to_string_lossy().to_string();
    let mut s = Session::with_demo();
    for (command, wrong) in [
        ("export.importPresets", "not an export preset"),
        ("metadata.importPresets", "not a metadata preset"),
        ("mask.importEffects", "not a local adjustment preset"),
    ] {
        let r = s.execute(command, &json!({"paths": [named]})).unwrap();
        let rows = r["failed"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{command}: {r}");
        assert_eq!(rows[0][0].as_str(), Some(named.as_str()), "{command}: {r}");
        let why = rows[0][1].as_str().unwrap_or_default();
        assert!(!why.is_empty() && why != wrong, "{command}: the zip's own reason, not {wrong:?}: {r}");
    }
    // a file that is no zip stays "not a preset" where it is named, and nothing where it was only found
    let plain = dir.join("notes.xmp");
    std::fs::write(&plain, "<x/>").unwrap();
    // found in a folder walked, not named: the effects importer used to say nothing at all about the damaged zip, and says
    // nothing about the file that is no preset
    let r = s.execute("mask.importEffects", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    let rows = r["failed"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "only the damaged zip: {r}");
    assert!(rows[0][0].as_str().unwrap().ends_with("bad.zip"), "{r}");
    let r = s.execute("mask.importEffects", &json!({"paths": [plain.to_string_lossy()]})).unwrap();
    assert_eq!(r["failed"][0][1], "not a local adjustment preset", "{r}");
}

/// The settings of a Lightroom export preset's table `body`, and the report rows.
fn lr_table(body: &str) -> (serde_json::Map<String, Value>, Vec<String>) {
    let v = crate::preset_import::parse_lua(&format!("{{ {body} }}")).unwrap();
    export_preset_files::lr_export_params(&v)
}

/// A truncated or unparsable export preset file says why in `failed`, at the top level and inside a zip (it was "not an
/// export preset", or nothing at all); the import of every kind of preset still leaves a file it can't read to the others.
#[test]
fn an_unreadable_export_preset_file_is_named_with_its_parse_error() {
    let dir = temp_dir("export-truncated");
    let good = export_preset_file(vec![json!({"name": "Good", "params": {"format": "jpeg"}})]);
    let cut = &good[..good.len() / 2];
    let lua = lr_export("/tmp/x");
    let cut_lua = &lua.as_bytes()[..lua.len() / 2];
    let broken: &[(&str, &[u8])] = &[("cut.lcexport", cut), ("cut.json", cut), ("cut.lrtemplate", cut_lua), ("other.lcexport", b"{}")];
    for (name, bytes) in broken {
        let f = dir.join(name);
        std::fs::write(&f, bytes).unwrap();
        let r = Session::new().execute("export.importPresets", &json!({"paths": [f.to_string_lossy()]})).unwrap();
        let lines = failed_lines(&r);
        assert!(lines.len() == 1 && lines[0].contains(name) && lines[0].contains("not "), "{name}: {lines:?}");
        assert!(!lines[0].ends_with("not an export preset"), "{name} says why: {lines:?}");
    }
    let mut entries = broken.to_vec();
    entries.push(("good.lcexport", &good));
    entries.push(("notes.json", b"{\"some\": \"other app\"}"));
    let z = dir.join("bundle.zip");
    std::fs::write(&z, crate::preset_import::tests::zip(&entries, true)).unwrap();
    let mut s = Session::new();
    let r = s.execute("export.importPresets", &json!({"paths": [z.to_string_lossy()]})).unwrap();
    assert_eq!(s.export_presets.len(), 1, "{r}");
    let lines = failed_lines(&r).join("\n");
    for (name, _) in broken {
        assert!(lines.contains(&format!("bundle.zip/{name}: ")), "missing {name}: {lines}");
    }
    assert!(!lines.contains("notes.json"), "a readable file of another kind is not a failure: {lines}");
    // the import of every kind: a file that may be another kind's is left to it, ours is not
    for (name, bytes) in [("cut.json", cut), ("cut.lrtemplate", cut_lua)] {
        assert!(export_preset_files::parse_bytes(name, bytes).is_none(), "{name}");
    }
    assert!(export_preset_files::parse_bytes("cut.lcexport", cut).unwrap().is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A metadata option that is unknown or unreadable embeds nothing, and "minimize" doesn't undo that; an unreadable
/// "minimize" is taken as on, never loosening a stricter option.
#[test]
fn lightroom_metadata_settings_that_cannot_be_read_stay_strict() {
    for option in ["\"somethingNew\"", "5"] {
        for minimize in ["true", "false", "\"perhaps\""] {
            let (o, unmapped) = lr_table(&format!("format = \"JPEG\", embeddedMetadataOption = {option}, minimizeEmbeddedMetadata = {minimize}"));
            assert_eq!(o["metadata"], "none", "{option} {minimize}: {unmapped:?}");
            assert!(unmapped.iter().any(|u| u.contains("no metadata is embedded")), "{unmapped:?}");
        }
    }
    for (option, want) in [("\"all\"", "copyright"), ("\"copyrightAndContactOnly\"", "copyrightContact"), ("\"none\"", "none")] {
        let (o, unmapped) = lr_table(&format!("format = \"JPEG\", embeddedMetadataOption = {option}, minimizeEmbeddedMetadata = \"perhaps\""));
        assert_eq!(o["metadata"], want, "{option}");
        assert!(unmapped.iter().any(|u| u.contains("minimize embedded metadata")), "{option}: {unmapped:?}");
    }
    let (o, unmapped) = lr_table("format = \"JPEG\", minimizeEmbeddedMetadata = {}");
    assert_eq!(o["metadata"], "copyright", "no option stated: {unmapped:?}");
    let (o, unmapped) = lr_table("format = \"JPEG\", embeddedMetadataOption = \"all\", minimizeEmbeddedMetadata = false");
    assert_eq!(o["metadata"], "all");
    assert!(!unmapped.iter().any(|u| u.contains("minimize")), "{unmapped:?}");
}

/// A megapixel or percentage size outside what the exporter takes is reported, not dropped without a word.
#[test]
fn lightroom_sizes_out_of_range_are_reported() {
    for (kind, key, ours, value, kept) in [
        ("megapixels", "size_megapixels", "megapixels", "9999.5", true),
        ("megapixels", "size_megapixels", "megapixels", "10000", false),
        ("megapixels", "size_megapixels", "megapixels", "0", false),
        ("percentage", "size_percentage", "percent", "10000", true),
        ("percentage", "size_percentage", "percent", "10000.5", false),
        ("percentage", "size_percentage", "percent", "-1", false),
    ] {
        let (o, unmapped) = lr_table(&format!("format = \"JPEG\", size_doConstrain = true, size_resizeType = \"{kind}\", {key} = {value}"));
        assert_eq!(o.contains_key(ours), kept, "{kind} {value}: {o:?}");
        assert_eq!(unmapped.iter().any(|u| u.contains("out of range")), !kept, "{kind} {value}: {unmapped:?}");
    }
}

/// A dry run lists what a real import would add: the second of two identical presets is skipped in both.
#[test]
fn a_dry_run_skips_duplicates_as_the_import_does() {
    let dir = temp_dir("export-dry");
    let f = dir.join("twice.lcexport");
    let one = json!({"name": "Twice", "params": {"format": "jpeg"}});
    std::fs::write(&f, export_preset_file(vec![one.clone(), one])).unwrap();
    let mut s = Session::new();
    let listed = |r: &Value| -> Vec<(String, bool)> {
        r["imported"].as_array().unwrap().iter().map(|x| (x["name"].as_str().unwrap().to_string(), x["skipped"] == true)).collect()
    };
    let dry = s.execute("export.importPresets", &json!({"paths": [f.to_string_lossy()], "dryRun": true})).unwrap();
    assert!(s.export_presets.is_empty());
    let real = s.execute("export.importPresets", &json!({"paths": [f.to_string_lossy()]})).unwrap();
    assert_eq!(listed(&dry), listed(&real));
    assert_eq!(listed(&dry), [("Twice".to_string(), false), ("Twice".to_string(), true)]);
    let _ = std::fs::remove_dir_all(&dir);
}

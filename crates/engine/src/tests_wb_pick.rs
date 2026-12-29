//! The White Balance Selector sets the white that makes the spot it samples neutral, however dark the spot is,
//! as long as `wb_sample` accepts it. A spot darker than auto white balance's floor (1 % luminance) used to come
//! back as As Shot, reported as applied: the click changed nothing and said nothing.

use serde_json::json;

use crate::Session;

/// A library holding one photo of each colour (8-bit sRGB), in that order.
fn photos(colours: &[[u8; 3]]) -> (lcc_testkit::TempDir, Session, Vec<u64>) {
    let root = lcc_testkit::TempDir::new("lcc-wb-pick");
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    let paths: Vec<String> = colours
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let img = lcc_raster::Rgba8 { width: 16, height: 16, data: vec![[c[0], c[1], c[2], 255]; 256] };
            let p = root.join(format!("c{i}.png"));
            std::fs::write(&p, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap()).unwrap();
            p.to_string_lossy().to_string()
        })
        .collect();
    let ids =
        s.execute("library.import", &json!({"paths": paths})).unwrap()["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    (root, s, ids)
}

fn pick(s: &mut Session, id: u64) -> serde_json::Value {
    s.execute("library.select", &json!({"ids": [id], "active": id})).unwrap();
    s.execute("develop.wbPick", &json!({"x": 0.5, "y": 0.5})).unwrap()
}

fn white(v: &serde_json::Value) -> (f64, f64) {
    (v["temp"].as_f64().unwrap(), v["tint"].as_f64().unwrap())
}

#[test]
fn a_dark_spot_sets_the_same_white_as_a_bright_spot_of_its_colour() {
    // one warm grey at three levels (8-bit values whose linear ratios agree to 0.03 %): linear about (0.074,
    // 0.052, 0.033), ten times darker (about 0.55 % luminance: under auto white balance's 1 % floor, its
    // brightest channel above `WB_DARK`), and darker still (under `WB_DARK`)
    let (_root, mut s, ids) = photos(&[[77, 64, 51], [21, 16, 11], [3, 2, 2]]);
    let as_shot =
        lcc_pipeline::local::effective_wb(&s.source_info(lcc_catalog::PhotoId(ids[1])), &s.develop_of(lcc_catalog::PhotoId(ids[1])).unwrap());

    let bright = pick(&mut s, ids[0]);
    assert_eq!(bright["applied"], true, "{bright}");

    let dark = pick(&mut s, ids[1]);
    assert_eq!(dark["applied"], true, "{dark}");
    let (b, d) = (white(&bright), white(&dark));
    assert_ne!(d, as_shot, "the dark spot's own white, not As Shot: {dark}");
    // the same colour, but for 8-bit rounding
    assert!((b.0 - d.0).abs() <= 60.0 && (b.1 - d.1).abs() <= 3.0, "bright {bright}, dark {dark}");
    let dev = s.develop_of(lcc_catalog::PhotoId(ids[1])).unwrap();
    assert_eq!((dev.wb.temp, dev.wb.tint), d, "and the photo has it");

    // darker still is refused, with its reason, and changes nothing
    let refused = pick(&mut s, ids[2]);
    assert_eq!((refused["applied"].clone(), refused["refused"].clone()), (json!(false), json!("dark")), "{refused}");
}

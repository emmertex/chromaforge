//! The retouch of people's parts: each section changes only its own part, as its sliders say, the
//! same at any size; nothing without a part found, or with its eye off.

use lcc_develop::{DevelopSettings, PartRequest, RetouchAnalysis, RetouchMask, RetouchPart, SegMask};
use lcc_geom::Orientation;
use lcc_raster::Rgb32f;

use crate::geometry::Frame;
use crate::retouch;

/// Settings `s` with part `part` (of everyone) found where `inside(x, y)` (normalized) on a 256 grid.
pub(crate) fn with_part(mut s: DevelopSettings, part: RetouchPart, inside: impl Fn(f64, f64) -> bool) -> DevelopSettings {
    let side = 256;
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) = (((i % side) as f64 + 0.5) / side as f64, ((i / side) as f64 + 0.5) / side as f64);
            if inside(x, y) { 12.0 } else { -12.0 }
        })
        .collect();
    let mask = RetouchMask { part, person: 0, seg: Some(SegMask::from_logits(side, &logits)) };
    let mut a = s.retouch_analysis.take().unwrap_or(RetouchAnalysis {
        orientation: Orientation::Normal,
        frame: lcc_develop::AnalysisFrame::Photo,
        masks: vec![],
    });
    a.masks.retain(|m| m.part != part);
    a.masks.push(mask);
    s.retouch_analysis = Some(a);
    s
}

pub(crate) fn run(img: &mut Rgb32f, s: &DevelopSettings) {
    let frame = Frame::new(img.width, img.height, s, true);
    let ppl = frame.px_per_long(img.width);
    retouch::apply(img, s, &frame, ppl);
}

pub(crate) fn lum(p: [f32; 3]) -> f32 {
    0.2627 * p[0] + 0.678 * p[1] + 0.0593 * p[2]
}

/// log2 of red over green, and of green over blue: how warm and how yellow a pixel is.
pub(crate) fn warmth(p: [f32; 3]) -> (f32, f32) {
    ((p[0] / p[1]).log2(), (p[1] / p[2]).log2())
}

/// A disc of radius 0.15 at (0.35, 0.5): the part.
pub(crate) fn disc(x: f64, y: f64) -> bool {
    (x - 0.35).hypot(y - 0.5) < 0.15
}

#[test]
fn whiten_takes_the_yellow_out_of_the_teeth_and_nothing_else() {
    // yellowish teeth on the left, the same colour elsewhere (lips, skin, a wall: never touched)
    let teeth = [0.62f32, 0.55, 0.36];
    let before = Rgb32f::from_fn(600, 400, |_, _| teeth);
    let mut s = DevelopSettings::default();
    s.retouch.teeth.whiten = 100.0;
    s.retouch.teeth.brighten = 50.0;
    let s = with_part(s, RetouchPart::Teeth, disc);
    let mut after = before.clone();
    run(&mut after, &s);
    let (i, o) = (after.data[200 * 600 + 210], after.data[200 * 600 + 500]);
    let (w0, y0) = warmth(teeth);
    let (w1, y1) = warmth(i);
    assert!(y1 < 0.5 * y0 && w1 < 0.6 * w0, "less yellow: {y0} → {y1}, {w0} → {w1}");
    assert!(lum(i) > lum(teeth) * 1.15, "brighter: {} → {}", lum(teeth), lum(i));
    assert_eq!(o, teeth, "outside the teeth nothing changes");
    // a gentle Whiten alone barely brightens
    let mut s2 = s.clone();
    s2.retouch.teeth = lcc_develop::RetouchTeeth { whiten: 30.0, ..Default::default() };
    let mut gentle = before.clone();
    run(&mut gentle, &s2);
    let g = gentle.data[200 * 600 + 210];
    assert!(lum(g) / lum(teeth) < 1.05 && warmth(g).1 < y0, "{g:?}");
}

#[test]
fn nothing_changes_while_off_without_a_part_or_with_its_eye_off() {
    let px = [0.62f32, 0.55, 0.36];
    let before = Rgb32f::from_fn(300, 200, |_, _| px);
    let mut on = DevelopSettings::default();
    on.retouch.teeth.whiten = 80.0;
    let found = with_part(on.clone(), RetouchPart::Teeth, disc);
    let mut eye_off = found.clone();
    eye_off.set_section_enabled("teeth", false);
    let mut all_off = found.clone();
    all_off.set_section_enabled("retouch", false);
    let mut turned = found.clone();
    turned.orientation = Orientation::Rotate90;
    let mut not_there = on.clone();
    not_there.retouch_analysis = Some(RetouchAnalysis {
        orientation: Orientation::Normal,
        frame: lcc_develop::AnalysisFrame::Photo,
        masks: vec![RetouchMask { part: RetouchPart::Teeth, person: 0, seg: None }],
    });
    let mut other_person = found.clone();
    other_person.retouch.teeth.person = 2;
    for (what, s) in [
        ("off", with_part(DevelopSettings::default(), RetouchPart::Teeth, disc)),
        ("not looked for", on),
        ("eye", eye_off),
        ("Retouch's eye", all_off),
        ("turned since", turned),
        ("none found", not_there),
        ("another person", other_person),
    ] {
        let mut img = before.clone();
        run(&mut img, &s);
        assert_eq!(img.data, before.data, "{what}");
        assert!(retouch::key(&s).is_none() && !retouch::active(&s), "{what}");
    }
    assert!(retouch::key(&found).is_some() && retouch::active(&found));
    let _ = PartRequest { part: RetouchPart::Teeth, person: 0 };
}

#[test]
fn a_preview_and_an_export_change_the_part_alike() {
    // the same photo at two sizes: the change at the same normalized point matches
    let px = [0.62f32, 0.55, 0.36];
    let mut s = DevelopSettings::default();
    s.retouch.teeth.whiten = 70.0;
    s.retouch.teeth.brighten = 40.0;
    let s = with_part(s, RetouchPart::Teeth, disc);
    let at = |w: usize| {
        let mut img = Rgb32f::from_fn(w, w * 2 / 3, |_, _| px);
        run(&mut img, &s);
        img.data[(w / 3) * w + (w * 35 / 100)]
    };
    let (small, big) = (at(300), at(1800));
    for k in 0..3 {
        assert!((small[k] - big[k]).abs() < 0.01, "{small:?} vs {big:?}");
    }
}

#[test]
fn old_and_default_edits_render_bit_identical_with_the_stage_in() {
    use crate::{RenderRequest, SourceInfo, render};
    let src = Rgb32f::from_fn(320, 240, |x, y| [0.1 + x as f32 / 400.0, 0.3, 0.05 + y as f32 / 300.0]);
    let info = SourceInfo::default();
    let req = RenderRequest::fit(320, 240);
    let mut old = DevelopSettings::default();
    old.light.exposure = 0.4;
    old.color.saturation = 20.0;
    // an edit saved before Retouch existed reads back the same and keeps its key
    let reread = DevelopSettings::from_json(&old.to_json()).unwrap();
    assert_eq!(reread, old);
    let base = render(&src, &info, &old, &req).image;
    assert_eq!(render(&src, &info, &reread, &req).image.data, base.data);
    // parts found but every slider at zero: the stage is inert, bit for bit
    let found = with_part(old.clone(), RetouchPart::Teeth, disc);
    assert!(!retouch::active(&found) && retouch::key(&found).is_none());
    assert_eq!(render(&src, &info, &found, &req).image.data, base.data);
    // and with a slider up it shows
    let mut on = found.clone();
    on.retouch.teeth.whiten = 100.0;
    assert_ne!(render(&src, &info, &on, &req).image.data, base.data);
}

/// A part's coverage follows the photo's content through the lens correction, the keystone, the turns and the flips (the
/// grid the models made is on the photo before the warp): a part found on a bright dot is still on the dot in the render.
#[test]
fn a_part_found_on_the_photo_is_on_the_same_content_through_the_warp() {
    let at = (310.0, 70.0);
    for (name, edit) in crate::tests_skin::warped_edits() {
        let mut s = DevelopSettings::default();
        edit(&mut s);
        let (frame, w, h, dot) = crate::tests_skin::dot_in_render(&s, at);
        let p = frame.source_to_photo(lcc_geom::Point::new(at.0 / 400.0, at.1 / 300.0));
        let (ow, oh) = (frame.ow, frame.oh);
        let side = 256;
        let logits: Vec<f32> = (0..side * side)
            .map(|i| {
                let (x, y) = (((i % side) as f64 + 0.5) / side as f64, ((i / side) as f64 + 0.5) / side as f64);
                if ((x - p.x) * ow).hypot((y - p.y) * oh) < 20.0 { 12.0 } else { -12.0 }
            })
            .collect();
        let grid = crate::masks::SegGrid::new(&SegMask::from_logits(side, &logits)).expect("a grid");
        let (x0, y0, cover) = retouch::coverage(&grid, &frame, w, h).unwrap_or_else(|| panic!("{name}: the part is in the render"));
        let (mut n, mut cx, mut cy) = (0.0f64, 0.0f64, 0.0f64);
        for (i, c) in cover.data.iter().enumerate() {
            let (x, y) = ((i % cover.width + x0) as f64 + 0.5, (i / cover.width + y0) as f64 + 0.5);
            n += f64::from(*c);
            cx += f64::from(*c) * x;
            cy += f64::from(*c) * y;
        }
        let (cx, cy) = (cx / n, cy / n);
        assert!(
            (cx - dot.x).hypot(cy - dot.y) < 3.0,
            "{name}: the coverage is centred at ({cx:.1}, {cy:.1}), the dot is at ({:.1}, {:.1})",
            dot.x,
            dot.y
        );
    }
}

/// The box the stored grid's cells reach in the render holds the whole grid's coverage even where the warp bends its
/// edges (a lens's barrel bows the edge of a box outward past its corners).
#[test]
fn the_box_a_part_covers_holds_all_of_it_under_a_strong_lens_correction() {
    let mut s = DevelopSettings::default();
    s.optics.distortion = -100.0;
    let frame = Frame::new(400, 300, &s, false);
    let on = frame.for_mask(true);
    let (w, h) = (400, 300);
    // a wide strip along the top edge of the photo: its middle bows away from the corners' line
    let b = [0.05, 0.02, 0.95, 0.12];
    let (x0, x1, y0, y1) = crate::skin::photo_box_in_output(&on, b, w, h).expect("the strip is in the render");
    let to_photo = on.out_to_mask(w, h);
    let mut outside_the_box = 0;
    for y in 0..h {
        for x in 0..w {
            let n = to_photo.apply(lcc_geom::Point::new(x as f64 + 0.5, y as f64 + 0.5));
            let inside = n.x >= b[0] && n.x <= b[2] && n.y >= b[1] && n.y <= b[3];
            if inside && !((x0..x1).contains(&x) && (y0..y1).contains(&y)) {
                outside_the_box += 1;
            }
        }
    }
    assert_eq!(outside_the_box, 0, "{outside_the_box} pixels of the strip fall outside the box {x0}..{x1} x {y0}..{y1}");
}

/// The teeth's mask from a model grid much coarser than the photo (16² cells of 50 px on 800 px) follows
/// the tooth's edge, not the grid's cells: the half-coverage contour lies within a few pixels of the
/// hard edge in the photo along its whole length, and moves smoothly from row to row (the model's
/// bilinear contour was off by up to half a cell and showed as steps and blocks).
#[test]
fn the_mask_of_a_coarse_grid_follows_the_photos_edge_not_the_grids_cells() {
    let (w, h) = (800usize, 600usize);
    let tooth = |x: usize, y: usize| disc((x as f64 + 0.5) / w as f64, (y as f64 + 0.5) / h as f64);
    let img = Rgb32f::from_fn(w, h, |x, y| if tooth(x, y) { [0.62, 0.55, 0.36] } else { [0.30, 0.30, 0.30] });
    let side = 16;
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) = (((i % side) as f64 + 0.5) / side as f64, ((i / side) as f64 + 0.5) / side as f64);
            if disc(x, y) { 12.0 } else { -12.0 }
        })
        .collect();
    let grid = crate::masks::SegGrid::new(&SegMask::from_logits(side, &logits)).expect("a grid");
    let frame = Frame::new(w, h, &DevelopSettings::default(), true);
    let (x0, y0, cover) = retouch::refined_coverage(&grid, &frame, &img, w, h).expect("the mask covers part of the photo");
    // the photo's tooth: an ellipse of 120 × 90 px half axes at (280, 300)
    let (cx, cy, rx, ry) = (0.35 * w as f64, 0.5 * h as f64, 0.15 * w as f64, 0.15 * h as f64);
    let mut left = Vec::new();
    let mut worst = 0.0_f64;
    for y in (cy - 0.8 * ry) as usize..(cy + 0.8 * ry) as usize {
        let Some(row) = y.checked_sub(y0).filter(|r| *r < cover.height).map(|r| &cover.data[r * cover.width..(r + 1) * cover.width]) else {
            panic!("row {y} is outside the mask's box");
        };
        let u = (y as f64 + 0.5 - cy) / ry;
        let half = rx * (1.0 - u * u).sqrt();
        // (a contour that is nearly horizontal, near the tooth's top and bottom, moves sideways by a lot for a small
        // step across it: the error is the distance to the edge across it, not along the row)
        let across = 1.0 / (1.0 + (rx / ry * u / (1.0 - u * u).sqrt()).powi(2)).sqrt();
        let found = row.iter().position(|c| *c >= 0.5).map(|x| (x + x0) as f64);
        let found = found.expect("the mask reaches the tooth");
        let right = row.iter().rposition(|c| *c >= 0.5).map(|x| (x + x0 + 1) as f64).expect("the mask reaches the tooth");
        worst = f64::max(worst, f64::max((found - (cx - half)).abs(), (right - (cx + half)).abs()) * across);
        left.push(found);
    }
    // (the model's cells say only "tooth" or "not" at their centres: where the photo's edge runs between two
    // centres the contour can sit a few pixels off, a fifth of a cell at most; unrefined it sat up to half a cell
    // off, 25 px, and showed as steps)
    assert!(worst <= 8.0, "the mask's edge is {worst} px from the photo's, across the edge");
    let steps = left.windows(2).map(|p| (p[1] - p[0]).abs()).fold(0.0, f64::max);
    assert!(steps <= 4.0, "the edge moves by {steps} px between two rows");
}
